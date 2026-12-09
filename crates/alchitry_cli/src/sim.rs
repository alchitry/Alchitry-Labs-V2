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
use alchitry_diagnostics::Severity;
use alchitry_library::ComponentLibrary;
use alchitry_project::{FileRole, Language, Workspace};
use alchitry_sim::{
    RunSummary, SimOptions, TestReport, TestStatus, Trace, detect_sv_bench_top, parse_simulator,
    run_python_tests_with_cancel, run_sv_bench_with_cancel, stage,
};
use alchitry_toolchain::Toolchain;

use crate::{collect_source_files, find_project_file, has_extension, print_project_diagnostics};

pub fn run(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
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
            index += 1;
            let value = args
                .get(index)
                .and_then(|value| value.to_str())
                .ok_or_else(sim_usage_error)?;
            filter = Some(value.to_owned());
        } else if arg == "--simulator" {
            index += 1;
            let value = args
                .get(index)
                .and_then(|value| value.to_str())
                .ok_or_else(sim_usage_error)?;
            simulator = Some(
                parse_simulator(value)
                    .map_err(|message| IoError::new(ErrorKind::InvalidInput, message))?,
            );
        } else if arg == "--trace" {
            index += 1;
            let value = args
                .get(index)
                .and_then(|value| value.to_str())
                .ok_or_else(sim_usage_error)?;
            trace = match value.to_ascii_lowercase().as_str() {
                "fst" => Trace::Fst,
                "vcd" => Trace::Vcd,
                "none" => Trace::None,
                other => {
                    return Err(IoError::new(
                        ErrorKind::InvalidInput,
                        format!("unknown trace format '{other}'; expected fst, vcd, or none"),
                    )
                    .into());
                }
            };
        } else if arg == "--out" {
            index += 1;
            let value = args.get(index).ok_or_else(sim_usage_error)?;
            out_dir = Some(PathBuf::from(value));
        } else if arg == "--jobs" || arg == "-j" {
            index += 1;
            let value = args
                .get(index)
                .and_then(|value| value.to_str())
                .ok_or_else(sim_usage_error)?;
            jobs = value.parse::<usize>().map_err(|_| {
                IoError::new(
                    ErrorKind::InvalidInput,
                    format!("invalid --jobs value '{value}'"),
                )
            })?;
            if jobs == 0 {
                return Err(IoError::new(ErrorKind::InvalidInput, "--jobs must be >= 1").into());
            }
        } else if arg == "--report" {
            index += 1;
            let value = args.get(index).ok_or_else(sim_usage_error)?;
            report_path = Some(PathBuf::from(value));
        } else if arg == "--top" {
            index += 1;
            let value = args
                .get(index)
                .and_then(|value| value.to_str())
                .ok_or_else(sim_usage_error)?;
            top = Some(value.to_owned());
        } else if arg == "--board" {
            index += 1;
            let value = args
                .get(index)
                .and_then(|value| value.to_str())
                .ok_or_else(sim_usage_error)?;
            board = Some(Board::from_name(value).ok_or_else(|| {
                IoError::new(ErrorKind::InvalidInput, format!("unknown board '{value}'"))
            })?);
        } else if arg == "--components" {
            index += 1;
            let value = args.get(index).ok_or_else(sim_usage_error)?;
            component_paths.push(PathBuf::from(value));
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
    let has_alp_arg = positional
        .iter()
        .any(|path| path.is_file() && has_extension(path, "alp"));

    for path in &positional {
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
    let library = ComponentLibrary::new(component_paths);

    let default_out_base = if let Some(project_file) = find_project_file(&project_inputs)? {
        let text = fs::read_to_string(&project_file)?;
        workspace.load_project(&project_file, text, &library);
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

    if let Some(board) = board {
        workspace.set_board(Some(board));
    }
    if let Some(top) = top {
        workspace.set_top(Some(top));
    }

    let diagnostics = workspace.diagnostics();
    let has_errors = diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error);
    if has_errors {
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

    let out_dir = out_dir.unwrap_or_else(|| default_out_base.join("sim_out"));
    let staged = stage(&mut workspace, out_dir.join("staged"))?;

    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_flag = cancelled.clone();
    let _ = ctrlc::set_handler(move || {
        cancel_flag.store(true, Ordering::SeqCst);
    });

    let options = SimOptions {
        out_dir,
        simulator,
        default_simulator: alchitry_sim::Simulator::Icarus,
        trace,
        jobs,
        filter: filter.clone(),
    };

    let mut reports = run_python_tests_with_cancel(
        &staged,
        &py_tests,
        &toolchain,
        &options,
        &mut workspace,
        &cancelled,
        &mut |_| {},
    );

    let lower_filter = filter.as_deref().map(str::to_ascii_lowercase);
    for bench in &sv_benches {
        if let Some(pattern) = &lower_filter {
            let path_text = bench.to_string_lossy().to_ascii_lowercase();
            if !path_text.contains(pattern) {
                continue;
            }
        }
        reports.push(run_sv_bench_with_cancel(
            &staged, bench, &toolchain, &options, &cancelled,
        ));
    }

    let summary = RunSummary::from_reports(reports);
    print_summary(&summary);

    if let Some(report_path) = report_path {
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

fn canonical_or_clone(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn sim_usage_error() -> IoError {
    IoError::new(
        ErrorKind::InvalidInput,
        "usage: alchitry sim <project.alp | paths...> [TESTS...] [-k <pattern>] [--simulator icarus|verilator] [--trace fst|vcd|none] [--out <dir>] [--jobs N] [--report <file.json>]",
    )
}
