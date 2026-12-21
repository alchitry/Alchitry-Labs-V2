use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use alchitry_build::{BuildConfig, build};
use alchitry_library::ComponentLibrary;
use alchitry_project::Language;
use alchitry_sim::{
    PyDriverEvent, RunSummary, SimOptions, SimulationEvent, SimulationRequest, Trace,
    run_project_tests_with_cancel,
};
use alchitry_toolchain::Toolchain;

use crate::services::project::load_saved_workspace_with_library;

use super::{JobEvent, finish_job};

pub(super) fn run_build(
    project: &Path,
    config: &BuildConfig,
    component_library: &ComponentLibrary,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = (|| {
        let (mut workspace, info) = load_saved_workspace_with_library(project, component_library)?;
        let directory = info
            .path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("build");
        let result = build(&mut workspace, &directory, config, cancelled, |line| {
            let _ = events.send_blocking(JobEvent::Output(line.to_owned()));
        })
        .map_err(|error| error.to_string())?;
        let _ = events.send_blocking(JobEvent::BuildReport {
            timing: result.timing.clone(),
            utilization: result.utilization.clone(),
        });
        let mut message = format!("Build completed: {}", result.prepared.directory.display());
        if let Some(bitstream) = result.bitstream {
            message.push_str(&format!("\nBitstream: {}", bitstream.display()));
        }
        if let Some(timing) = result.timing {
            message.push_str(&format!(
                "\nTiming constraints met: {}",
                timing.constraints_met
            ));
            if let Some(wns) = timing.wns_ns {
                message.push_str(&format!("\nWorst negative slack: {wns} ns"));
            }
            if let Some(tns) = timing.tns_ns {
                message.push_str(&format!("\nTotal negative slack: {tns} ns"));
            }
        }
        Ok::<_, String>(message)
    })();
    finish_job(result, cancelled, events);
}

pub(super) fn run_simulation(
    project: &Path,
    component_library: &ComponentLibrary,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = (|| {
        let (mut workspace, info) = load_saved_workspace_with_library(project, component_library)?;
        let toolchain = Toolchain::locate().map_err(|missing| missing.hint)?;
        let mut python_tests = Vec::new();
        let mut system_verilog_benches = Vec::new();
        for file in workspace.test_files() {
            match file.language {
                Language::Python => python_tests.push(file.path.clone()),
                Language::SystemVerilog => system_verilog_benches.push(file.path.clone()),
                _ => {}
            }
        }
        if python_tests.is_empty() && system_verilog_benches.is_empty() {
            return Err(
                "No Python or SystemVerilog testbenches are registered in this project.".to_owned(),
            );
        }
        let root = info.path.parent().unwrap_or_else(|| Path::new("."));
        let output_directory = root.join("sim_out");
        let options = SimOptions {
            out_dir: output_directory.clone(),
            simulator: None,
            default_simulator: alchitry_sim::Simulator::Icarus,
            trace: Trace::Fst,
            jobs: 1,
            filter: None,
        };
        let summary = run_project_tests_with_cancel(
            SimulationRequest {
                workspace: &mut workspace,
                output_directory: &output_directory,
                python_tests: &python_tests,
                system_verilog_benches: &system_verilog_benches,
                toolchain: &toolchain,
                options: &options,
                cancelled,
            },
            &mut |event| match event {
                SimulationEvent::Python(PyDriverEvent::CacheHit(target)) => {
                    let _ = events
                        .send_blocking(JobEvent::Output(format!("Simulation cache hit: {target}")));
                }
                SimulationEvent::Python(PyDriverEvent::TestResult(report))
                | SimulationEvent::SystemVerilog(report) => {
                    let _ = events.send_blocking(JobEvent::TestReport(report.clone()));
                }
                SimulationEvent::Summary(summary) => {
                    let _ = events.send_blocking(JobEvent::Output(format_summary(summary)));
                }
            },
        )
        .map_err(|error| error.to_string())?;
        Ok::<_, String>((format_summary(&summary), summary.success()))
    })();
    match result {
        Ok((message, success)) => {
            let _ = events.send_blocking(JobEvent::Finished { message, success });
        }
        Err(_) if cancelled.load(Ordering::Acquire) => {
            let _ = events.send_blocking(JobEvent::Cancelled);
        }
        Err(error) => {
            let _ = events.send_blocking(JobEvent::Failed(error));
        }
    }
}

fn format_summary(summary: &RunSummary) -> String {
    format!(
        "{} passed, {} failed, {} errored, {} skipped",
        summary.passed, summary.failed, summary.errored, summary.skipped
    )
}
