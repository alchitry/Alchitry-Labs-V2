use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
};

use alchitry_build::{BuildConfig, build};
use alchitry_project::Language;
use alchitry_sim::{
    PyDriverEvent, RunSummary, SimOptions, SimulationEvent, SimulationRequest, Trace,
    run_project_tests_with_cancel,
};
use alchitry_toolchain::Toolchain;

use crate::project::load_saved_workspace;

#[derive(Clone)]
pub(super) struct JobControl {
    pub id: u64,
    cancelled: Arc<AtomicBool>,
}

impl JobControl {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub(super) struct JobHandle {
    pub control: JobControl,
    pub events: async_channel::Receiver<JobEvent>,
}

#[derive(Clone, Debug)]
pub(super) enum JobEvent {
    Output(String),
    TestReport(alchitry_sim::TestReport),
    Finished { message: String, success: bool },
    Failed(String),
    Cancelled,
}

enum JobKind {
    Build(BuildConfig),
    Simulation,
}

impl JobHandle {
    pub fn build(project: PathBuf, config: BuildConfig) -> Self {
        Self::start(project, JobKind::Build(config))
    }

    pub fn simulation(project: PathBuf) -> Self {
        Self::start(project, JobKind::Simulation)
    }

    fn start(project: PathBuf, kind: JobKind) -> Self {
        static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);
        let control = JobControl {
            id: NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        let (sender, events) = async_channel::unbounded();
        let worker_control = control.clone();
        thread::Builder::new()
            .name("alchitry-project-job".to_owned())
            .spawn(move || {
                if worker_control.cancelled.load(Ordering::Acquire) {
                    let _ = sender.send_blocking(JobEvent::Cancelled);
                    return;
                }
                match kind {
                    JobKind::Build(config) => {
                        run_build(&project, &config, &worker_control.cancelled, &sender)
                    }
                    JobKind::Simulation => {
                        run_simulation(&project, &worker_control.cancelled, &sender)
                    }
                }
            })
            .expect("start project job worker");
        Self { control, events }
    }
}

fn run_build(
    project: &Path,
    config: &BuildConfig,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = (|| {
        let (mut workspace, info) = load_saved_workspace(project)?;
        let directory = info
            .path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("build");
        let result = build(&mut workspace, &directory, config, cancelled, |line| {
            let _ = events.send_blocking(JobEvent::Output(line.to_owned()));
        })
        .map_err(|error| error.to_string())?;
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

fn run_simulation(
    project: &Path,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = (|| {
        let (mut workspace, info) = load_saved_workspace(project)?;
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

fn finish_job(
    result: Result<String, String>,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    match result {
        Ok(message) => {
            let _ = events.send_blocking(JobEvent::Finished {
                message,
                success: true,
            });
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

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::atomic::Ordering};

    use alchitry_build::BuildConfig;

    use super::{JobEvent, JobHandle};

    #[test]
    fn build_job_reports_missing_project_and_cancel_control_is_shared() {
        let project = std::env::temp_dir().join(format!(
            "alchitry-gui-missing-job-{}.alp",
            std::process::id()
        ));
        assert!(!project.exists());
        let job = JobHandle::build(project, BuildConfig::default());
        let control = job.control.clone();
        control.cancel();
        assert!(control.cancelled.load(Ordering::Acquire));
        assert!(matches!(
            job.events.recv_blocking(),
            Ok(JobEvent::Cancelled | JobEvent::Failed(_))
        ));
    }

    #[test]
    fn simulation_job_reports_project_open_errors_as_events() {
        let project = PathBuf::from("/path/that/does/not/exist/alchitry-gui-job.alp");
        let job = JobHandle::simulation(project);
        assert!(matches!(
            job.events.recv_blocking(),
            Ok(JobEvent::Failed(_))
        ));
    }

    #[test]
    fn build_job_uses_configured_tool_path_and_reports_actionable_missing_tool_error() {
        use alchitry_library::{create_project, list_templates};

        let root =
            std::env::temp_dir().join(format!("alchitry-gui-build-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let template = list_templates()
            .unwrap()
            .into_iter()
            .find(|template| template.id == "Lucid/Base Project/Base Project.alp")
            .unwrap();
        let board = template
            .compatible_boards
            .iter()
            .copied()
            .find(|board| board.family() == alchitry_boards::FpgaFamily::Artix7)
            .unwrap();
        let alp = create_project(&template.id, "BuildCfgTest", board, root.join("proj")).unwrap();

        let missing_vivado = root.join("missing-vivado");
        let config = BuildConfig {
            vivado_path: Some(missing_vivado.clone()),
            ..BuildConfig::default()
        };
        let job = JobHandle::build(alp, config);
        let mut events = Vec::new();
        while let Ok(event) = job.events.recv_blocking() {
            let terminal = matches!(
                event,
                JobEvent::Finished { .. } | JobEvent::Failed(_) | JobEvent::Cancelled
            );
            events.push(event);
            if terminal {
                break;
            }
        }
        let Some(JobEvent::Failed(error)) = events.last() else {
            panic!("expected Failed event, got {events:?}");
        };
        assert!(error.contains("Vivado"), "error was: {error}");
        assert!(
            error.contains(&missing_vivado.display().to_string()),
            "error was: {error}"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
