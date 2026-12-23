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
    let has_project_arg = parsed.positional.iter().any(|path| {
        (path.is_file() && has_extension(path, "alp"))
            || (path.is_dir()
                && find_project_file(std::slice::from_ref(path))
                    .ok()
                    .flatten()
                    .is_some())
    });

    for path in &parsed.positional {
        if path.is_file() && has_extension(path, "py") {
            explicit_py_tests.push(canonical_or_clone(path));
        } else if has_project_arg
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

    if !has_project_arg && let Some(checker) = alchitry_python::TyChecker::from_environment() {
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

fn format_summary(summary: &RunSummary) -> String {
    use std::fmt::Write;

    let mut out = String::new();
    let mut by_file = BTreeMap::<PathBuf, Vec<&TestReport>>::new();
    for report in &summary.reports {
        by_file.entry(report.file.clone()).or_default().push(report);
    }
    for (file, file_reports) in &by_file {
        let _ = writeln!(out, "{}", file.display());
        for report in file_reports {
            let status = match report.status {
                TestStatus::Passed => "PASSED",
                TestStatus::Failed => "FAILED",
                TestStatus::Errored => "ERROR",
                TestStatus::Skipped => "SKIPPED",
                TestStatus::ExpectedFailure => "XFAIL",
            };
            let _ = writeln!(
                out,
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
        let _ = writeln!(out, "\nFailures:");
        for report in failures {
            let _ = writeln!(out, "--- {}::{} ---", report.file.display(), report.name);
            if let Some((path, line)) = &report.location {
                let _ = writeln!(out, "at {}:{line}", path.display());
            }
            if let Some(message) = &report.message {
                let _ = writeln!(out, "{message}");
            }
            if let Some(traceback) = &report.traceback {
                let _ = writeln!(out, "{traceback}");
            } else if !report.output.is_empty() {
                let _ = writeln!(out, "{}", report.output);
            }
            if let Some(waveform) = &report.waveform {
                let _ = writeln!(out, "waveform: {}", waveform.display());
            }
        }
    }

    let _ = writeln!(
        out,
        "\n{} passed, {} failed, {} errored, {} skipped",
        summary.passed, summary.failed, summary.errored, summary.skipped
    );
    out
}

fn print_summary(summary: &RunSummary) {
    print!("{}", format_summary(summary));
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_sim::{RunSummary, TestReport, TestStatus};

    use super::{format_summary, parse_trace};
    use alchitry_sim::Trace;

    fn report(name: &str, status: TestStatus) -> TestReport {
        TestReport {
            name: name.to_owned(),
            file: PathBuf::from("tests/test_demo.py"),
            kind: alchitry_sim::TestKind::Python,
            status,
            sim_time_ps: 1000,
            wall_ms: 12,
            message: None,
            traceback: None,
            location: None,
            waveform: None,
            output: String::new(),
            target_module: None,
            ports: Vec::new(),
            name_map: None,
        }
    }

    #[test]
    fn parse_trace_handles_case_insensitivity_and_invalid_values() {
        assert_eq!(parse_trace("FST").unwrap(), Trace::Fst);
        assert_eq!(parse_trace("vcd").unwrap(), Trace::Vcd);
        assert_eq!(parse_trace("None").unwrap(), Trace::None);
        assert!(parse_trace("ghw").is_err());
    }

    #[test]
    fn format_summary_renders_all_statuses_and_failure_details() {
        let mut failed = report("test_fail", TestStatus::Failed);
        failed.location = Some((PathBuf::from("tests/test_demo.py"), 42));
        failed.message = Some("assertion boom".to_owned());
        failed.traceback = Some("Traceback:\n  assert False".to_owned());
        failed.waveform = Some(PathBuf::from("sim_out/test_fail.fst"));

        let mut errored = report("test_err", TestStatus::Errored);
        errored.output = "compile failed on line 3".to_owned();

        let summary = RunSummary::from_reports(vec![
            report("test_ok", TestStatus::Passed),
            report("test_skip", TestStatus::Skipped),
            report("test_xfail", TestStatus::ExpectedFailure),
            failed,
            errored,
        ]);

        let text = format_summary(&summary);
        assert!(text.contains("PASSED  test_ok (12 ms, 1000 ps)"), "{text}");
        assert!(text.contains("SKIPPED test_skip"), "{text}");
        assert!(text.contains("XFAIL   test_xfail"), "{text}");
        assert!(text.contains("FAILED  test_fail"), "{text}");
        assert!(text.contains("ERROR   test_err"), "{text}");
        assert!(text.contains("Failures:"), "{text}");
        assert!(text.contains("at tests/test_demo.py:42"), "{text}");
        assert!(text.contains("assertion boom"), "{text}");
        assert!(text.contains("Traceback:\n  assert False"), "{text}");
        assert!(text.contains("waveform: sim_out/test_fail.fst"), "{text}");
        assert!(text.contains("compile failed on line 3"), "{text}");
        assert!(
            text.contains("2 passed, 1 failed, 1 errored, 1 skipped"),
            "{text}"
        );
    }

    #[test]
    fn format_summary_omits_failures_section_when_all_pass() {
        let summary = RunSummary::from_reports(vec![report("test_ok", TestStatus::Passed)]);
        let text = format_summary(&summary);
        assert!(!text.contains("Failures:"), "{text}");
        assert!(text.contains("1 passed, 0 failed, 0 errored, 0 skipped"));
    }
}
