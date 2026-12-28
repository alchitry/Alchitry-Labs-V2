use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use alchitry_project::Workspace;
use alchitry_toolchain::Toolchain;

use crate::{
    PyDriverEvent, RunSummary, SimError, SimOptions, TestReport, run_python_tests_with_cancel,
    run_sv_bench_with_cancel, stage::stage_with_benches,
};

#[derive(Clone, Debug)]
pub enum SimulationEvent {
    Python(PyDriverEvent),
    SystemVerilog(TestReport),
    Summary(RunSummary),
}

pub struct SimulationRequest<'a> {
    pub workspace: &'a mut Workspace,
    pub output_directory: &'a Path,
    pub python_tests: &'a [PathBuf],
    pub system_verilog_benches: &'a [PathBuf],
    pub toolchain: &'a Toolchain,
    pub options: &'a SimOptions,
    pub cancelled: &'a AtomicBool,
}

pub fn run_project_tests_with_cancel(
    request: SimulationRequest<'_>,
    on_event: &mut impl FnMut(&SimulationEvent),
) -> Result<RunSummary, SimError> {
    let staged = stage_with_benches(
        request.workspace,
        request.output_directory.join("staged"),
        request.system_verilog_benches,
    )?;
    let mut reports = run_python_tests_with_cancel(
        &staged,
        request.python_tests,
        request.toolchain,
        request.options,
        request.workspace,
        request.cancelled,
        &mut |event| on_event(&SimulationEvent::Python(event.clone())),
    );

    let lower_filter = request
        .options
        .filter
        .as_deref()
        .map(str::to_ascii_lowercase);
    for bench in request.system_verilog_benches {
        if request.cancelled.load(Ordering::Relaxed) {
            break;
        }
        if let Some(pattern) = &lower_filter {
            let path_text = bench.to_string_lossy().to_ascii_lowercase();
            if !path_text.contains(pattern) {
                continue;
            }
        }
        let report = run_sv_bench_with_cancel(
            &staged,
            bench,
            request.toolchain,
            request.options,
            request.cancelled,
        );
        on_event(&SimulationEvent::SystemVerilog(report.clone()));
        reports.push(report);
    }

    let summary = RunSummary::from_reports(reports);
    on_event(&SimulationEvent::Summary(summary.clone()));
    Ok(summary)
}

pub fn run_project_tests(
    workspace: &mut Workspace,
    output_directory: impl AsRef<Path>,
    python_tests: &[PathBuf],
    system_verilog_benches: &[PathBuf],
    toolchain: &Toolchain,
    options: &SimOptions,
    on_event: &mut impl FnMut(&SimulationEvent),
) -> Result<RunSummary, SimError> {
    let cancelled = AtomicBool::new(false);
    run_project_tests_with_cancel(
        SimulationRequest {
            workspace,
            output_directory: output_directory.as_ref(),
            python_tests,
            system_verilog_benches,
            toolchain,
            options,
            cancelled: &cancelled,
        },
        on_event,
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_project::{FileRole, Workspace};
    use alchitry_toolchain::Profile;

    use crate::{SimOptions, SimulationEvent, run_project_tests, test_toolchain};

    #[test]
    fn run_project_tests_handles_empty_suites_and_filters_out_unmatched_sv_benches() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "top.luc",
                "module top (input a, output b) {\n    always {\n        b = a\n    }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));

        let out =
            std::env::temp_dir().join(format!("alchitry-sim-run-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);

        let mut tc = test_toolchain();
        tc.installed.profiles = vec![Profile::Sim];
        let options = SimOptions {
            out_dir: out.join("sim"),
            filter: Some("only_matching_pattern".to_owned()),
            ..SimOptions::default()
        };

        let mut saw_summary = false;
        let summary = run_project_tests(
            &mut workspace,
            &out,
            &[],
            &[PathBuf::from("tests/unrelated_tb.sv")],
            &tc,
            &options,
            &mut |event| {
                if matches!(event, SimulationEvent::Summary(_)) {
                    saw_summary = true;
                }
            },
        )
        .unwrap();

        assert!(saw_summary);
        assert!(summary.reports.is_empty());
        assert!(summary.success());
        let _ = std::fs::remove_dir_all(&out);
    }
}
