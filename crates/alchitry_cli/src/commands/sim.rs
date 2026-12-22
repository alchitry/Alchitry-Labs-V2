use std::{
    collections::BTreeMap,
    error::Error,
    ffi::OsString,
    fs,
    io::{Error as IoError, ErrorKind},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use alchitry_boards::Board;
use alchitry_library::ComponentLibrary;
use alchitry_project::{FileRole, Language, Workspace};
use alchitry_sim::{
    RunSummary, SimOptions, SimulationRequest, Simulator, TestReport, TestStatus, Trace,
    detect_sv_bench_top, parse_simulator, run_project_tests_with_cancel,
};
use alchitry_toolchain::Toolchain;

use super::{has_error_diagnostics, print_project_diagnostics};
use crate::cli::{
    apply_workspace_overrides, canonical_or_clone, collect_source_files, find_project_file,
    has_extension, load_project_workspace, next_arg_path, next_arg_str, parse_board, parse_jobs,
    sim_usage_error,
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SimArgs {
    pub(crate) positional: Vec<PathBuf>,
    pub(crate) component_paths: Vec<PathBuf>,
    pub(crate) top: Option<String>,
    pub(crate) board: Option<Board>,
    pub(crate) filter: Option<String>,
    pub(crate) simulator: Option<Simulator>,
    pub(crate) trace: Trace,
    pub(crate) out_dir: Option<PathBuf>,
    pub(crate) jobs: usize,
    pub(crate) report_path: Option<PathBuf>,
}

pub(crate) fn parse_sim_args(args: &[OsString]) -> Result<SimArgs, Box<dyn Error>> {
    let mut positional = Vec::<PathBuf>::new();
    let mut component_paths = Vec::<PathBuf>::new();
    let mut top = None::<String>;
    let mut board = None::<Board>;
    let mut filter = None::<String>;
    let mut simulator = None;
    let mut trace = Trace::Fst;
    let mut out_dir = None::<PathBuf>;
    let mut jobs = 1usize;
    let mut report_path = None::<PathBuf>;

    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_os_str();
        if arg == "-k" || arg == "--filter" {
            filter = Some(next_arg_str(args, &mut index, sim_usage_error)?.to_owned());
        } else if arg == "--simulator" {
            let value = next_arg_str(args, &mut index, sim_usage_error)?;
            simulator = Some(
                parse_simulator(value)
                    .map_err(|message| IoError::new(ErrorKind::InvalidInput, message))?,
            );
        } else if arg == "--trace" {
            let value = next_arg_str(args, &mut index, sim_usage_error)?;
            trace = parse_trace(value)?;
        } else if arg == "--out" {
            out_dir = Some(next_arg_path(args, &mut index, sim_usage_error)?);
        } else if arg == "--jobs" || arg == "-j" {
            let value = next_arg_str(args, &mut index, sim_usage_error)?;
            jobs = parse_jobs(value, "--jobs must be >= 1")?;
        } else if arg == "--report" {
            report_path = Some(next_arg_path(args, &mut index, sim_usage_error)?);
        } else if arg == "--top" {
            top = Some(next_arg_str(args, &mut index, sim_usage_error)?.to_owned());
        } else if arg == "--board" {
            let value = next_arg_str(args, &mut index, sim_usage_error)?;
            board = Some(parse_board(value)?);
        } else if arg == "--components" {
            component_paths.push(next_arg_path(args, &mut index, sim_usage_error)?);
        } else if arg.to_string_lossy().starts_with('-') {
            return Err(sim_usage_error().into());
        } else {
            positional.push(PathBuf::from(arg));
        }
        index += 1;
    }

    if positional.is_empty() {
        return Err(sim_usage_error().into());
    }

    Ok(SimArgs {
        positional,
        component_paths,
        top,
        board,
        filter,
        simulator,
        trace,
        out_dir,
        jobs,
        report_path,
    })
}

fn parse_trace(value: &str) -> Result<Trace, IoError> {
    match value.to_ascii_lowercase().as_str() {
        "fst" => Ok(Trace::Fst),
        "vcd" => Ok(Trace::Vcd),
        "none" => Ok(Trace::None),
        other => Err(IoError::new(
            ErrorKind::InvalidInput,
            format!("unknown trace format '{other}'; expected fst, vcd, or none"),
        )),
    }
}

pub(crate) fn run(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_sim_args(args)?;

    let toolchain = match Toolchain::locate() {
        Ok(toolchain) => toolchain,
        Err(missing) => {
            eprintln!("{}", missing.hint);
            return Ok(1);
        }
    };

    let mut project_inputs = Vec::<PathBuf>::new();
    let mut explicit_py_tests = Vec::<PathBuf>::new();
    let mut explicit_sv_benches = Vec::<PathBuf>::new();
    let has_alp_arg = parsed
        .positional
        .iter()
        .any(|path| path.is_file() && has_extension(path, "alp"));

    for path in &parsed.positional {
        if path.is_file() && has_extension(path, "py") {
            explicit_py_tests.push(canonical_or_clone(path));
        } else if has_alp_arg
            && path.is_file()
            && (has_extension(path, "sv") || has_extension(path, "v"))
        {
            explicit_sv_benches.push(canonical_or_clone(path));
        } else {
            project_inputs.push(path.clone());
        }
    }

    let mut workspace = Workspace::new();
    let library = ComponentLibrary::new(parsed.component_paths);

    let default_out_base = if let Some(project_file) = find_project_file(&project_inputs)? {
        load_project_workspace(&mut workspace, &project_file, &library)?;
        project_file
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    } else {
        let sources = collect_source_files(&project_inputs)?;
        for path in sources {
            let text = fs::read_to_string(&path)?;
            let is_sv_bench = (has_extension(&path, "sv") || has_extension(&path, "v"))
                && detect_sv_bench_top(&path, &text).is_ok();
            let role = if is_sv_bench {
                explicit_sv_benches.push(canonical_or_clone(&path));
                FileRole::Test
            } else {
                FileRole::Source
            };
            workspace
                .upsert_file(&path, text, role)
                .map_err(|error| IoError::new(ErrorKind::InvalidInput, error))?;
        }
        PathBuf::from(".")
    };

    if !has_alp_arg && let Some(checker) = alchitry_python::TyChecker::from_environment() {
        workspace.set_python_checker(checker);
    }
    for path in &explicit_py_tests {
        let text = fs::read_to_string(path)?;
        workspace.upsert_file(path, text, FileRole::Test)?;
    }

    apply_workspace_overrides(&mut workspace, parsed.board, parsed.top);

    let diagnostics = workspace.diagnostics();
    if has_error_diagnostics(&diagnostics) {
        print_project_diagnostics(&workspace, &diagnostics);
        return Ok(1);
    }

    let explicit_tests_supplied = !explicit_py_tests.is_empty() || !explicit_sv_benches.is_empty();
    let (py_tests, sv_benches) = if explicit_tests_supplied {
        (explicit_py_tests, explicit_sv_benches)
    } else {
        let mut py = Vec::new();
        let mut sv = Vec::new();
        for file in workspace.test_files() {
            match file.language {
                Language::Python => py.push(PathBuf::from(&file.path)),
                Language::SystemVerilog => sv.push(PathBuf::from(&file.path)),
                _ => {}
            }
        }
        (py, sv)
    };

    if py_tests.is_empty() && sv_benches.is_empty() {
        eprintln!("no test files found (pass test paths or add `testFiles` to the .alp project)");
        return Ok(1);
    }

    let out_dir = parsed
        .out_dir
        .unwrap_or_else(|| default_out_base.join("sim_out"));
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_flag = cancelled.clone();
    let _ = ctrlc::set_handler(move || {
        cancel_flag.store(true, Ordering::SeqCst);
    });

    let options = SimOptions {
        out_dir: out_dir.clone(),
        simulator: parsed.simulator,
        default_simulator: Simulator::Icarus,
        trace: parsed.trace,
        jobs: parsed.jobs,
        filter: parsed.filter,
    };

    let summary = run_project_tests_with_cancel(
        SimulationRequest {
            workspace: &mut workspace,
            output_directory: &out_dir,
            python_tests: &py_tests,
            system_verilog_benches: &sv_benches,
            toolchain: &toolchain,
            options: &options,
            cancelled: &cancelled,
        },
        &mut |_| {},
    )?;
    print_summary(&summary);

    if let Some(report_path) = parsed.report_path {
        if let Some(parent) = report_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(&report_path, serde_json::to_vec_pretty(&summary)?)?;
    }

    Ok(if summary.success() { 0 } else { 1 })
}

fn print_summary(summary: &RunSummary) {
    let mut by_file = BTreeMap::<PathBuf, Vec<&TestReport>>::new();
    for report in &summary.reports {
        by_file.entry(report.file.clone()).or_default().push(report);
    }
    for (file, file_reports) in &by_file {
        println!("{}", file.display());
        for report in file_reports {
            let status = match report.status {
                TestStatus::Passed => "PASSED",
                TestStatus::Failed => "FAILED",
                TestStatus::Errored => "ERROR",
                TestStatus::Skipped => "SKIPPED",
                TestStatus::ExpectedFailure => "XFAIL",
            };
            println!(
                "  {status:<7} {} ({} ms, {} ps)",
                report.name, report.wall_ms, report.sim_time_ps
            );
        }
    }

    let failures: Vec<&TestReport> = summary
        .reports
        .iter()
        .filter(|report| matches!(report.status, TestStatus::Failed | TestStatus::Errored))
        .collect();
    if !failures.is_empty() {
        println!("\nFailures:");
        for report in failures {
            println!("--- {}::{} ---", report.file.display(), report.name);
            if let Some((path, line)) = &report.location {
                println!("at {}:{line}", path.display());
            }
            if let Some(message) = &report.message {
                println!("{message}");
            }
            if let Some(traceback) = &report.traceback {
                println!("{traceback}");
            } else if !report.output.is_empty() {
                println!("{}", report.output);
            }
            if let Some(waveform) = &report.waveform {
                println!("waveform: {}", waveform.display());
            }
        }
    }

    println!(
        "\n{} passed, {} failed, {} errored, {} skipped",
        summary.passed, summary.failed, summary.errored, summary.skipped
    );
}
