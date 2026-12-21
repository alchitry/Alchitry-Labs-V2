use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_build::{
    BuildConfig, BuildError, TimingSummary, UtilizationSummary, board_bin_path, build,
    generate_mig_core, initialize_template_ip_cores, open_ip_catalog, regenerate_ip_cores,
};
use alchitry_interface::{
    LogListener, ProgressBarHandle, UsbUtil, erase, load_file, set_log_listener,
};
use alchitry_project::{Language, sync_project_ip_cores};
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
    BuildReport {
        timing: Option<TimingSummary>,
        utilization: Option<UtilizationSummary>,
    },
    Finished {
        message: String,
        success: bool,
    },
    Failed(String),
    Cancelled,
}

enum JobKind {
    Build(BuildConfig),
    Load(LoadTarget),
    Simulation,
    RegenerateIpCores {
        board: Board,
        cores_dir: PathBuf,
        xci_files: Vec<PathBuf>,
        vivado_path: Option<PathBuf>,
    },
    VivadoIpCatalog {
        board: Board,
        cores_dir: PathBuf,
        vivado_path: Option<PathBuf>,
    },
    GenerateMigCore {
        board: Board,
        cores_dir: PathBuf,
        vivado_path: Option<PathBuf>,
    },
    InitializeTemplateIpCores {
        board: Board,
        cores_dir: PathBuf,
        requires_mig: bool,
        vivado_path: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LoadTarget {
    Ram,
    Flash,
    Erase,
}

impl JobHandle {
    #[cfg(test)]
    pub(super) fn for_test() -> (async_channel::Sender<JobEvent>, Self) {
        let (sender, events) = async_channel::unbounded();
        let control = JobControl {
            id: 0,
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        (sender, Self { control, events })
    }

    pub fn build(project: PathBuf, config: BuildConfig) -> Self {
        Self::start(project, JobKind::Build(config))
    }

    pub fn simulation(project: PathBuf) -> Self {
        Self::start(project, JobKind::Simulation)
    }

    pub fn load(project: PathBuf, target: LoadTarget) -> Self {
        Self::start(project, JobKind::Load(target))
    }

    pub fn regenerate_ip_cores(
        project: PathBuf,
        board: Board,
        cores_dir: PathBuf,
        xci_files: Vec<PathBuf>,
        vivado_path: Option<PathBuf>,
    ) -> Self {
        Self::start(
            project,
            JobKind::RegenerateIpCores {
                board,
                cores_dir,
                xci_files,
                vivado_path,
            },
        )
    }

    pub fn open_ip_catalog(
        project: PathBuf,
        board: Board,
        cores_dir: PathBuf,
        vivado_path: Option<PathBuf>,
    ) -> Self {
        Self::start(
            project,
            JobKind::VivadoIpCatalog {
                board,
                cores_dir,
                vivado_path,
            },
        )
    }

    pub fn generate_mig_core(
        project: PathBuf,
        board: Board,
        cores_dir: PathBuf,
        vivado_path: Option<PathBuf>,
    ) -> Self {
        Self::start(
            project,
            JobKind::GenerateMigCore {
                board,
                cores_dir,
                vivado_path,
            },
        )
    }

    pub fn initialize_template_ip_cores(
        project: PathBuf,
        board: Board,
        cores_dir: PathBuf,
        requires_mig: bool,
        vivado_path: Option<PathBuf>,
    ) -> Self {
        Self::start(
            project,
            JobKind::InitializeTemplateIpCores {
                board,
                cores_dir,
                requires_mig,
                vivado_path,
            },
        )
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
                    JobKind::Load(target) => {
                        run_load(&project, target, &worker_control.cancelled, &sender)
                    }
                    JobKind::Simulation => {
                        run_simulation(&project, &worker_control.cancelled, &sender)
                    }
                    JobKind::RegenerateIpCores {
                        board,
                        cores_dir,
                        xci_files,
                        vivado_path,
                    } => run_ip_regeneration(
                        &project,
                        board,
                        &cores_dir,
                        &xci_files,
                        vivado_path.as_deref(),
                        &worker_control.cancelled,
                        &sender,
                    ),
                    JobKind::VivadoIpCatalog {
                        board,
                        cores_dir,
                        vivado_path,
                    } => run_vivado_ip_catalog(
                        &project,
                        board,
                        &cores_dir,
                        vivado_path.as_deref(),
                        &worker_control.cancelled,
                        &sender,
                    ),
                    JobKind::GenerateMigCore {
                        board,
                        cores_dir,
                        vivado_path,
                    } => run_mig_generation(
                        &project,
                        board,
                        &cores_dir,
                        vivado_path.as_deref(),
                        &worker_control.cancelled,
                        &sender,
                    ),
                    JobKind::InitializeTemplateIpCores {
                        board,
                        cores_dir,
                        requires_mig,
                        vivado_path,
                    } => run_template_ip_initialization(
                        &project,
                        board,
                        &cores_dir,
                        requires_mig,
                        vivado_path.as_deref(),
                        &worker_control.cancelled,
                        &sender,
                    ),
                }
            })
            .expect("start project job worker");
        Self { control, events }
    }
}

fn run_load(
    project: &Path,
    target: LoadTarget,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = (|| {
        if cancelled.load(Ordering::Acquire) {
            return Err("Load was cancelled.".to_owned());
        }
        let (_, info) = load_saved_workspace(project)?;
        let board = info
            .board
            .ok_or_else(|| "A board must be selected before loading.".to_owned())?;
        let bin_path = if target == LoadTarget::Erase {
            None
        } else {
            let build_dir = info
                .path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("build");
            let bin_path = board_bin_path(build_dir, board);
            if !bin_path.is_file() {
                return Err(format!(
                    "Bitstream not found at {}. Build the project first.",
                    bin_path.display()
                ));
            }
            Some(bin_path)
        };
        if target == LoadTarget::Ram && board.family() == FpgaFamily::Ice40 {
            return Err(format!(
                "Loading {board} to RAM is not supported; load it to flash instead."
            ));
        }
        let attached_boards = UsbUtil::try_detect_attached_boards()
            .map_err(|error| format!("Could not detect attached boards: {error}"))?;
        if !attached_boards
            .get(&Some(board))
            .is_some_and(|count| *count > 0)
        {
            return Err(format!("No {board} found."));
        }
        if cancelled.load(Ordering::Acquire) {
            return Err("Load was cancelled.".to_owned());
        }

        set_log_listener(Some(Arc::new(JobLogListener {
            events: events.clone(),
        })));
        let listener_guard = JobLogListenerGuard;
        let loaded = match target {
            LoadTarget::Ram => load_file(
                board,
                0,
                bin_path
                    .as_deref()
                    .ok_or_else(|| "Missing bitstream path.".to_owned())?,
                false,
            ),
            LoadTarget::Flash => load_file(
                board,
                0,
                bin_path
                    .as_deref()
                    .ok_or_else(|| "Missing bitstream path.".to_owned())?,
                true,
            ),
            LoadTarget::Erase => erase(board, 0),
        }
        .map_err(|error| error.to_string())?;
        drop(listener_guard);
        if !loaded {
            return Err(format!("No {board} found."));
        }
        Ok(match target {
            LoadTarget::Ram => format!("Loaded {board} to RAM."),
            LoadTarget::Flash => format!("Loaded {board} to flash."),
            LoadTarget::Erase => format!("Erased flash on {board}."),
        })
    })();
    finish_job(result, cancelled, events);
}

struct JobLogListener {
    events: async_channel::Sender<JobEvent>,
}

impl JobLogListener {
    fn output(&self, message: impl Into<String>) {
        let _ = self.events.send_blocking(JobEvent::Output(message.into()));
    }
}

impl LogListener for JobLogListener {
    fn on_message(&self, message: &str) {
        self.output(message);
    }

    fn on_error(&self, message: &str) {
        self.output(format!("ERROR: {message}"));
    }

    fn on_success(&self, message: &str) {
        self.output(message);
    }

    fn start_progress(&self, task_name: &str, total: u64) -> Box<dyn ProgressBarHandle> {
        Box::new(JobProgressBar {
            events: self.events.clone(),
            task_name: task_name.to_owned(),
            total: total.max(1),
            current: 0,
            last_reported: 0,
            finished: false,
        })
    }
}

struct JobProgressBar {
    events: async_channel::Sender<JobEvent>,
    task_name: String,
    total: u64,
    current: u64,
    last_reported: u64,
    finished: bool,
}

impl JobProgressBar {
    fn report_progress(&mut self) {
        let percent = ((self.current.min(self.total) as u128 * 100) / self.total as u128) as u64;
        let rounded_percent = (percent / 10) * 10;
        while self.last_reported < rounded_percent {
            self.last_reported += 10;
            let _ = self.events.send_blocking(JobEvent::Output(format!(
                "{}: {}%",
                self.task_name, self.last_reported
            )));
        }
    }
}

impl ProgressBarHandle for JobProgressBar {
    fn step(&mut self) {
        self.step_by(1);
    }

    fn step_by(&mut self, n: u64) {
        self.current = self.current.saturating_add(n);
        self.report_progress();
    }

    fn step_to(&mut self, pos: u64) {
        self.current = pos;
        self.report_progress();
    }

    fn finish(&mut self) {
        if !self.finished {
            self.current = self.total;
            self.report_progress();
            self.finished = true;
        }
    }
}

impl Drop for JobProgressBar {
    fn drop(&mut self) {
        self.finish();
    }
}

struct JobLogListenerGuard;

impl Drop for JobLogListenerGuard {
    fn drop(&mut self) {
        set_log_listener(None);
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

fn run_ip_regeneration(
    project: &Path,
    board: Board,
    cores_dir: &Path,
    xci_files: &[PathBuf],
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = regenerate_ip_cores(
        board,
        cores_dir,
        xci_files,
        vivado_path,
        cancelled,
        |line| {
            let _ = events.send_blocking(JobEvent::Output(line.to_owned()));
        },
    );
    let result = complete_vivado_ip_job(
        result,
        project,
        events,
        &format!("IP cores regenerated for {board}."),
        "Vivado IP regeneration",
        true,
    );
    finish_job(result, cancelled, events);
}

fn run_vivado_ip_catalog(
    project: &Path,
    board: Board,
    cores_dir: &Path,
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = open_ip_catalog(board, cores_dir, vivado_path, cancelled, |line| {
        let _ = events.send_blocking(JobEvent::Output(line.to_owned()));
    });
    let result = complete_vivado_ip_job(
        result,
        project,
        events,
        "Vivado IP Catalog closed; project IP cores updated.",
        "Vivado IP Catalog",
        true,
    );
    finish_job(result, cancelled, events);
}

fn run_mig_generation(
    project: &Path,
    board: Board,
    cores_dir: &Path,
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = generate_mig_core(board, cores_dir, vivado_path, cancelled, |line| {
        let _ = events.send_blocking(JobEvent::Output(line.to_owned()));
    });
    let result = complete_vivado_ip_job(
        result,
        project,
        events,
        &format!("MIG core generated for {board}."),
        "Vivado MIG core generation",
        false,
    );
    finish_job(result, cancelled, events);
}

fn run_template_ip_initialization(
    project: &Path,
    board: Board,
    cores_dir: &Path,
    requires_mig: bool,
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = initialize_template_ip_cores(
        board,
        cores_dir,
        requires_mig,
        vivado_path,
        cancelled,
        |line| {
            let _ = events.send_blocking(JobEvent::Output(line.to_owned()));
        },
    );
    let result = complete_vivado_ip_job(
        result,
        project,
        events,
        &format!("Template IP cores generated for {board}."),
        "Vivado initial IP generation",
        true,
    );
    finish_job(result, cancelled, events);
}

fn complete_vivado_ip_job(
    result: Result<std::process::ExitStatus, BuildError>,
    project: &Path,
    events: &async_channel::Sender<JobEvent>,
    success_message: &str,
    launched_tool_name: &str,
    sync_on_tool_failure: bool,
) -> Result<String, String> {
    match result {
        Ok(_) => {
            report_ip_core_scan(project, events)?;
            Ok(success_message.to_owned())
        }
        Err(error) => {
            let process_exited = sync_on_tool_failure
                && matches!(
                    &error,
                    BuildError::ToolFailed { tool, .. } if tool == launched_tool_name
                );
            if process_exited {
                report_ip_core_scan(project, events).map_err(|scan_error| {
                    format!("{error}; additionally failed to sync IP cores: {scan_error}")
                })?;
            }
            Err(error.to_string())
        }
    }
}

fn report_ip_core_scan(
    project: &Path,
    events: &async_channel::Sender<JobEvent>,
) -> Result<(), String> {
    let scan = sync_project_ip_cores(project).map_err(|error| error.to_string())?;
    if scan.found.is_empty() && scan.missing_xci.is_empty() {
        let _ = events.send_blocking(JobEvent::Output("No IP cores found.".to_owned()));
    }
    for core in scan.found {
        let _ = events.send_blocking(JobEvent::Output(format!("Found IP core {core}.")));
    }
    for core in scan.missing_stub {
        let _ = events.send_blocking(JobEvent::Output(format!(
            "IP core {core} is missing its synthesis stub; keep Vivado open until synthesis finishes."
        )));
    }
    for core in scan.missing_xci {
        let _ = events.send_blocking(JobEvent::Output(format!(
            "IP core folder {core} does not contain an XCI file and was not registered."
        )));
    }
    Ok(())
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
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use alchitry_boards::Board;
    use alchitry_build::BuildConfig;
    use alchitry_library::{create_project, list_templates};

    use super::{JobEvent, JobHandle, LoadTarget};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-gui-load-job-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn create_cu_project(root: &Path) -> PathBuf {
        let template = list_templates()
            .unwrap()
            .into_iter()
            .find(|template| template.compatible_boards.contains(&Board::Cu))
            .expect("a project template compatible with the Cu board");
        create_project(&template.id, "LoadJobTest", Board::Cu, root.join("project")).unwrap()
    }

    fn terminal_event(job: JobHandle) -> JobEvent {
        while let Ok(event) = job.events.recv_blocking() {
            if matches!(
                event,
                JobEvent::Finished { .. } | JobEvent::Failed(_) | JobEvent::Cancelled
            ) {
                return event;
            }
        }
        panic!("job ended without a terminal event");
    }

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
    fn load_job_reports_missing_project_as_failed() {
        let temp = TestDirectory::new();
        let job = JobHandle::load(temp.0.join("missing.alp"), LoadTarget::Flash);
        assert!(matches!(terminal_event(job), JobEvent::Failed(_)));
    }

    #[test]
    fn load_job_without_bitstream_suggests_building_first() {
        let temp = TestDirectory::new();
        let project = create_cu_project(&temp.0);
        let job = JobHandle::load(project, LoadTarget::Flash);
        let JobEvent::Failed(error) = terminal_event(job) else {
            panic!("expected a failed load job");
        };
        assert!(
            error.contains("Build the project first"),
            "error was: {error}"
        );
    }

    #[test]
    fn cu_ram_load_is_rejected_with_flash_guidance_before_hardware_access() {
        let temp = TestDirectory::new();
        let project = create_cu_project(&temp.0);
        let bin_path =
            alchitry_build::board_bin_path(project.parent().unwrap().join("build"), Board::Cu);
        fs::create_dir_all(bin_path.parent().unwrap()).unwrap();
        fs::write(&bin_path, b"dummy bitstream").unwrap();

        let job = JobHandle::load(project, LoadTarget::Ram);
        let JobEvent::Failed(error) = terminal_event(job) else {
            panic!("expected a failed load job");
        };
        assert!(error.contains("flash"), "error was: {error}");
    }

    #[test]
    fn load_job_reports_project_without_board() {
        let temp = TestDirectory::new();
        let project = create_cu_project(&temp.0);
        let mut contents: serde_json::Value =
            serde_json::from_slice(&fs::read(&project).unwrap()).unwrap();
        contents["project"].as_object_mut().unwrap().remove("board");
        fs::write(&project, serde_json::to_vec_pretty(&contents).unwrap()).unwrap();

        let job = JobHandle::load(project, LoadTarget::Erase);
        let JobEvent::Failed(error) = terminal_event(job) else {
            panic!("expected a failed load job");
        };
        assert!(
            error.contains("board must be selected"),
            "error was: {error}"
        );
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
