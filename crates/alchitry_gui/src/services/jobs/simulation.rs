use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use alchitry_library::ComponentLibrary;
use alchitry_project::Language;
use alchitry_sim::{
    PyDriverEvent, RunSummary, SimOptions, SimulationEvent, SimulationRequest, Simulator, Trace,
    run_project_tests_with_cancel,
};
use alchitry_toolchain::Toolchain;

use crate::services::project::load_saved_workspace_with_library;

use super::JobEvent;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SimulationJobConfig {
    /// When `Some`, restricts the run to these specific testbench file paths.
    pub files: Option<Vec<PathBuf>>,
    /// Optional substring/test-name filter passed to the simulator runner.
    pub filter: Option<String>,
    /// Optional simulator override (`None` uses per-test decorator or default Icarus).
    pub simulator: Option<Simulator>,
}

impl SimulationJobConfig {
    pub(crate) fn all() -> Self {
        Self::default()
    }

    pub(crate) fn for_file(path: PathBuf) -> Self {
        Self {
            files: Some(vec![path]),
            filter: None,
            simulator: None,
        }
    }

    pub(crate) fn for_test(path: PathBuf, test_name: String) -> Self {
        Self {
            files: Some(vec![path]),
            filter: Some(test_name),
            simulator: None,
        }
    }

    pub(crate) fn with_simulator(mut self, simulator: Option<Simulator>) -> Self {
        self.simulator = simulator;
        self
    }

    pub(crate) fn status_title(&self) -> String {
        match (&self.files, &self.filter) {
            (Some(files), Some(filter)) if files.len() == 1 => {
                format!("Simulating {filter}")
            }
            (Some(files), None) if files.len() == 1 => {
                let name = files[0]
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("testbench");
                format!("Simulating {name}")
            }
            _ => "Running simulations".to_owned(),
        }
    }
}

pub(super) fn run_simulation(
    project: &Path,
    config: &SimulationJobConfig,
    component_library: &ComponentLibrary,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = (|| {
        let (mut workspace, info) = load_saved_workspace_with_library(project, component_library)?;
        let toolchain = Toolchain::locate().map_err(|missing| missing.hint)?;

        let (python_tests, system_verilog_benches) =
            collect_simulation_testbenches(&workspace, config.files.as_deref())?;

        let root = info.path.parent().unwrap_or_else(|| Path::new("."));
        let output_directory = root.join("sim_out");
        let jobs = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .clamp(1, 4);
        let options = SimOptions {
            out_dir: output_directory.clone(),
            simulator: config.simulator,
            default_simulator: Simulator::Icarus,
            trace: Trace::Fst,
            jobs,
            filter: config.filter.clone(),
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

fn collect_simulation_testbenches(
    workspace: &alchitry_project::Workspace,
    requested_files: Option<&[PathBuf]>,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let mut python_tests = Vec::new();
    let mut system_verilog_benches = Vec::new();
    if let Some(requested_files) = requested_files {
        for path in requested_files {
            let ext = path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            match ext.as_str() {
                "py" => python_tests.push(path.clone()),
                "sv" | "v" => system_verilog_benches.push(path.clone()),
                _ => {}
            }
        }
    } else {
        for file in workspace.test_files() {
            match file.language {
                Language::Python => python_tests.push(file.path.clone()),
                Language::SystemVerilog => system_verilog_benches.push(file.path.clone()),
                _ => {}
            }
        }
    }

    if python_tests.is_empty() && system_verilog_benches.is_empty() {
        return Err(
            "No Python or SystemVerilog testbenches are registered in this project.".to_owned(),
        );
    }
    Ok((python_tests, system_verilog_benches))
}

fn format_summary(summary: &RunSummary) -> String {
    format!(
        "{} passed, {} failed, {} errored, {} skipped",
        summary.passed, summary.failed, summary.errored, summary.skipped
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_project::{FileRole, Workspace};
    use alchitry_sim::RunSummary;

    use super::{SimulationJobConfig, collect_simulation_testbenches, format_summary};

    #[test]
    fn status_title_covers_all_single_file_and_filtered_test_configs() {
        assert_eq!(
            SimulationJobConfig::all().status_title(),
            "Running simulations"
        );
        assert_eq!(
            SimulationJobConfig::for_file(PathBuf::from("sim/tb_alu.sv")).status_title(),
            "Simulating tb_alu.sv"
        );
        assert_eq!(
            SimulationJobConfig::for_test(PathBuf::from("sim/test_alu.py"), "test_add".to_owned(),)
                .status_title(),
            "Simulating test_add"
        );
        let multi = SimulationJobConfig {
            files: Some(vec![PathBuf::from("a.py"), PathBuf::from("b.sv")]),
            filter: Some("test_add".to_owned()),
            simulator: None,
        };
        assert_eq!(multi.status_title(), "Running simulations");
    }

    #[test]
    fn collect_simulation_testbenches_classifies_extensions_and_errors_when_empty() {
        let workspace = Workspace::new();
        let requested = vec![
            PathBuf::from("sim/test_a.PY"),
            PathBuf::from("sim/tb_b.sv"),
            PathBuf::from("sim/tb_c.V"),
            PathBuf::from("source/ignored.luc"),
        ];
        let (py, sv) = collect_simulation_testbenches(&workspace, Some(&requested)).unwrap();
        assert_eq!(py, vec![PathBuf::from("sim/test_a.PY")]);
        assert_eq!(
            sv,
            vec![PathBuf::from("sim/tb_b.sv"), PathBuf::from("sim/tb_c.V")]
        );

        let err = collect_simulation_testbenches(&workspace, Some(&[PathBuf::from("top.luc")]))
            .unwrap_err();
        assert!(
            err.contains("No Python or SystemVerilog testbenches"),
            "{err}"
        );

        let err_workspace = collect_simulation_testbenches(&workspace, None).unwrap_err();
        assert!(
            err_workspace.contains("No Python or SystemVerilog testbenches"),
            "{err_workspace}"
        );

        let mut ws_with_tests = Workspace::new();
        ws_with_tests
            .upsert_file("sim/test_top.py", "def test_ok(): pass\n", FileRole::Test)
            .unwrap();
        ws_with_tests
            .upsert_file("sim/tb_top.sv", "module tb; endmodule\n", FileRole::Test)
            .unwrap();
        let (py, sv) = collect_simulation_testbenches(&ws_with_tests, None).unwrap();
        assert_eq!(py, vec![PathBuf::from("sim/test_top.py")]);
        assert_eq!(sv, vec![PathBuf::from("sim/tb_top.sv")]);
    }

    #[test]
    fn format_summary_renders_all_four_counters() {
        let summary = RunSummary {
            passed: 3,
            failed: 1,
            errored: 2,
            skipped: 4,
            reports: Vec::new(),
        };
        assert_eq!(
            format_summary(&summary),
            "3 passed, 1 failed, 2 errored, 4 skipped"
        );
    }
}
