mod build;
mod ip;
mod load;
mod simulation;

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
};

use alchitry_boards::Board;
use alchitry_build::{BuildConfig, TimingSummary, UtilizationSummary};
use alchitry_interface::LoadStage;
use alchitry_library::ComponentLibrary;

use crate::services::board_connections::BoardConnectionsHandle;

use build::run_build;
pub(crate) use build::{BUILD_FAILED, build_completed_status};
use ip::{
    run_ip_regeneration, run_mig_generation, run_template_ip_initialization, run_vivado_ip_catalog,
};
use load::{run_load, run_load_bin};
pub(crate) use simulation::SimulationJobConfig;
use simulation::run_simulation;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum IpRegenerationTarget {
    #[default]
    None,
    All,
    XciFiles(Vec<PathBuf>),
    CoreNames(Vec<String>),
}

#[derive(Clone)]
pub(crate) struct JobControl {
    pub id: u64,
    pub(super) cancelled: Arc<AtomicBool>,
    regenerating_ip: IpRegenerationTarget,
}

impl JobControl {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_regenerating_ip_core(&self, core_name: &str, xci_path: Option<&Path>) -> bool {
        match &self.regenerating_ip {
            IpRegenerationTarget::None => false,
            IpRegenerationTarget::All => true,
            IpRegenerationTarget::XciFiles(files) => {
                xci_path.is_some_and(|path| files.iter().any(|candidate| candidate == path))
            }
            IpRegenerationTarget::CoreNames(names) => {
                names.iter().any(|candidate| candidate == core_name)
            }
        }
    }
}

pub(crate) struct JobHandle {
    pub control: JobControl,
    pub events: async_channel::Receiver<JobEvent>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoadFailureKind {
    NoBoard,
    MissingBitstream,
    UnsupportedRam,
    NoBoardSelected,
    Hardware,
    Other,
}

#[derive(Clone, Debug)]
pub(crate) enum LoadEvent {
    Started {
        board: Option<Board>,
        target: LoadTarget,
        file_name: Option<String>,
        total_bytes: Option<u64>,
    },
    Stage(LoadStage),
    Progress {
        current: u64,
        total: u64,
    },
    FlashId(u32),
    Warning(String),
    LogLine(String),
    Succeeded {
        message: String,
    },
    Failed {
        kind: LoadFailureKind,
        title: String,
        summary: String,
        detail: Option<String>,
    },
    Cancelled,
}

#[derive(Clone, Debug)]
pub(crate) enum JobEvent {
    Output(String),
    Status(String),
    Load(LoadEvent),
    TestReport(alchitry_sim::TestReport),
    BuildReport {
        timing: Option<Box<TimingSummary>>,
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
    Build {
        config: BuildConfig,
        component_library: ComponentLibrary,
    },
    Load {
        target: LoadTarget,
        connections: BoardConnectionsHandle,
    },
    LoadBin {
        board: Board,
        board_index: usize,
        bin_path: Option<PathBuf>,
        target: LoadTarget,
        connections: BoardConnectionsHandle,
    },
    Simulation {
        config: SimulationJobConfig,
        component_library: ComponentLibrary,
    },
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
pub(crate) enum LoadTarget {
    Ram,
    Flash,
    Erase,
}

impl JobHandle {
    #[cfg(test)]
    pub(crate) fn for_test() -> (async_channel::Sender<JobEvent>, Self) {
        let (sender, events) = async_channel::unbounded();
        let control = JobControl {
            id: 0,
            cancelled: Arc::new(AtomicBool::new(false)),
            regenerating_ip: IpRegenerationTarget::None,
        };
        (sender, Self { control, events })
    }

    #[cfg(test)]
    pub(crate) fn for_test_regenerating_ip(
        xci_files: Vec<PathBuf>,
    ) -> (async_channel::Sender<JobEvent>, Self) {
        let (sender, events) = async_channel::unbounded();
        let regenerating_ip = if xci_files.is_empty() {
            IpRegenerationTarget::All
        } else {
            IpRegenerationTarget::XciFiles(xci_files)
        };
        let control = JobControl {
            id: 0,
            cancelled: Arc::new(AtomicBool::new(false)),
            regenerating_ip,
        };
        (sender, Self { control, events })
    }

    pub fn build(
        project: PathBuf,
        config: BuildConfig,
        component_library: ComponentLibrary,
    ) -> Self {
        Self::start(
            project,
            JobKind::Build {
                config,
                component_library,
            },
        )
    }

    pub fn simulation(
        project: PathBuf,
        config: SimulationJobConfig,
        component_library: ComponentLibrary,
    ) -> Self {
        Self::start(
            project,
            JobKind::Simulation {
                config,
                component_library,
            },
        )
    }

    pub fn load(project: PathBuf, target: LoadTarget, connections: BoardConnectionsHandle) -> Self {
        Self::start(
            project,
            JobKind::Load {
                target,
                connections,
            },
        )
    }

    pub fn load_bin(
        board: Board,
        board_index: usize,
        bin_path: Option<PathBuf>,
        target: LoadTarget,
        connections: BoardConnectionsHandle,
    ) -> Self {
        Self::start(
            PathBuf::new(),
            JobKind::LoadBin {
                board,
                board_index,
                bin_path,
                target,
                connections,
            },
        )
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
        let regenerating_ip = match &kind {
            JobKind::RegenerateIpCores { xci_files, .. } => {
                if xci_files.is_empty() {
                    IpRegenerationTarget::All
                } else {
                    IpRegenerationTarget::XciFiles(xci_files.clone())
                }
            }
            JobKind::GenerateMigCore { .. } => {
                IpRegenerationTarget::CoreNames(vec!["mig_7series_0".to_owned()])
            }
            JobKind::InitializeTemplateIpCores { .. } => IpRegenerationTarget::All,
            JobKind::Build { .. }
            | JobKind::Load { .. }
            | JobKind::LoadBin { .. }
            | JobKind::Simulation { .. }
            | JobKind::VivadoIpCatalog { .. } => IpRegenerationTarget::None,
        };
        let control = JobControl {
            id: NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed),
            cancelled: Arc::new(AtomicBool::new(false)),
            regenerating_ip,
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
                    JobKind::Build {
                        config,
                        component_library,
                    } => run_build(
                        &project,
                        &config,
                        &component_library,
                        &worker_control.cancelled,
                        &sender,
                    ),
                    JobKind::Load {
                        target,
                        connections,
                    } => run_load(
                        &project,
                        target,
                        &connections,
                        &worker_control.cancelled,
                        &sender,
                    ),
                    JobKind::LoadBin {
                        board,
                        board_index,
                        bin_path,
                        target,
                        connections,
                    } => run_load_bin(
                        board,
                        board_index,
                        bin_path.as_deref(),
                        target,
                        &connections,
                        &worker_control.cancelled,
                        &sender,
                    ),
                    JobKind::Simulation {
                        config,
                        component_library,
                    } => run_simulation(
                        &project,
                        &config,
                        &component_library,
                        &worker_control.cancelled,
                        &sender,
                    ),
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

pub(super) fn finish_job(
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

#[cfg(test)]
mod tests {
    use alchitry_library::ComponentLibrary;
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use alchitry_build::BuildConfig;
    use alchitry_library::{create_project, list_templates};

    use alchitry_boards::Board;
    use alchitry_interface::UsbBackend;

    use crate::services::board_connections::BoardConnectionsHandle;

    use super::{JobEvent, JobHandle, LoadTarget, SimulationJobConfig};

    fn test_connections() -> BoardConnectionsHandle {
        BoardConnectionsHandle::new_passive(UsbBackend::LibUsb)
    }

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
        let job = JobHandle::build(project, BuildConfig::default(), ComponentLibrary::default());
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
        let job = JobHandle::simulation(
            project,
            SimulationJobConfig::all(),
            ComponentLibrary::default(),
        );
        assert!(matches!(
            job.events.recv_blocking(),
            Ok(JobEvent::Failed(_))
        ));
    }

    #[test]
    fn load_job_reports_missing_project_as_failed() {
        let temp = TestDirectory::new();
        let job = JobHandle::load(
            temp.0.join("missing.alp"),
            LoadTarget::Flash,
            test_connections(),
        );
        assert!(matches!(terminal_event(job), JobEvent::Failed(_)));
    }

    #[test]
    fn load_job_without_bitstream_suggests_building_first() {
        let temp = TestDirectory::new();
        let project = create_cu_project(&temp.0);
        let job = JobHandle::load(project, LoadTarget::Flash, test_connections());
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
        let bin_path = alchitry_build::board_bitstream_path(
            project.parent().unwrap().join("build"),
            Board::Cu,
        );
        fs::create_dir_all(bin_path.parent().unwrap()).unwrap();
        fs::write(&bin_path, b"dummy bitstream").unwrap();

        let job = JobHandle::load(project, LoadTarget::Ram, test_connections());
        let JobEvent::Failed(error) = terminal_event(job) else {
            panic!("expected a failed load job");
        };
        assert!(error.contains("flash"), "error was: {error}");
    }

    #[test]
    fn au_load_rejects_invalid_bit_before_hardware_access() {
        let temp = TestDirectory::new();
        let project = create_cu_project(&temp.0);
        alchitry_project::set_project_board(&project, Board::Au).unwrap();
        let bit_path = alchitry_build::board_bitstream_path(
            project.parent().unwrap().join("build"),
            Board::Au,
        );
        assert_eq!(bit_path.extension().and_then(|e| e.to_str()), Some("bit"));
        fs::create_dir_all(bit_path.parent().unwrap()).unwrap();
        fs::write(&bit_path, b"corrupt bit file").unwrap();

        let job = JobHandle::load(project, LoadTarget::Ram, test_connections());
        let JobEvent::Failed(error) = terminal_event(job) else {
            panic!("expected a failed load job");
        };
        assert!(error.contains("Invalid bitstream"), "error was: {error}");
    }

    #[test]
    fn load_bin_rejects_invalid_and_ice40_bit_before_hardware_access() {
        let temp = TestDirectory::new();
        let corrupt_bit = temp.0.join("corrupt.bit");
        fs::write(&corrupt_bit, b"not a valid xilinx bit file").unwrap();

        let job = JobHandle::load_bin(
            Board::AuV2T35,
            0,
            Some(corrupt_bit.clone()),
            LoadTarget::Flash,
            test_connections(),
        );
        let JobEvent::Failed(error) = terminal_event(job) else {
            panic!("expected corrupt .bit load to fail");
        };
        assert!(error.contains("Invalid bitstream"), "error was: {error}");

        let cu_job = JobHandle::load_bin(
            Board::Cu,
            0,
            Some(corrupt_bit),
            LoadTarget::Flash,
            test_connections(),
        );
        let JobEvent::Failed(cu_error) = terminal_event(cu_job) else {
            panic!("expected .bit load on Cu to fail");
        };
        assert!(cu_error.contains("not supported"), "error was: {cu_error}");
    }

    #[test]
    fn load_job_reports_project_without_board() {
        let temp = TestDirectory::new();
        let project = create_cu_project(&temp.0);
        let mut contents: serde_json::Value =
            serde_json::from_slice(&fs::read(&project).unwrap()).unwrap();
        contents["project"].as_object_mut().unwrap().remove("board");
        fs::write(&project, serde_json::to_vec_pretty(&contents).unwrap()).unwrap();

        let job = JobHandle::load(project, LoadTarget::Erase, test_connections());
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
        let job = JobHandle::build(alp, config, ComponentLibrary::default());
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
