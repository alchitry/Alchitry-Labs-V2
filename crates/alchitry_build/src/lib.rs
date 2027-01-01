mod cdc_constraints;
mod compile_spec;
mod debug_build;
mod freshness;
mod icecube;
mod icestorm;
mod ip;
mod runner;
mod scripts;
mod stage;
mod timing;
mod timing_diagnosis;
mod timing_map;
mod timing_model;
mod tools;
mod utilization;
mod xray;

use std::{
    error::Error,
    fmt,
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::atomic::AtomicBool,
    time::SystemTime,
};

use alchitry_boards::Board;
use alchitry_diagnostics::Severity;
use alchitry_project::Workspace;
use lucid_sv::Translation;
use serde::{Deserialize, Serialize};

pub use debug_build::{
    DEBUG_MANIFEST_FILE, DEBUG_XDC_FILE, StagedDebugArtifacts, load_debug_manifest,
    resolve_clock_freq_from_constraints, resolve_clock_freq_from_constraints_and_native,
    resolve_clock_freq_from_timing, stage_debug_instrumentation,
};
pub use freshness::{
    BitstreamStatus, BuildTimingMeta, bitstream_status, is_bitstream_stale, read_build_timing_meta,
};
pub use ip::{
    create_ip_project_script, generate_mig_core, initialize_template_ip_cores, ip_project_file,
    ip_regeneration_script, mig_core_script, open_ip_catalog, regenerate_ip_cores,
    regenerate_ip_cores_with_progress, render_initial_ip_script,
};
pub use lucid_sv::NameMap;
pub use runner::{
    BuildReports, board_bin_path, board_bitstream_path, build_name_map_needs_refresh,
    build_name_map_needs_shapes, read_build_reports, read_build_reports_with_live_name_map,
};
pub use stage::stage_sources;
pub use timing::{
    ClockInteraction, ClockTiming, MappedTimingEndpoint, ModuleTimingHotspot,
    PostRoutePhysOptOutcome, ResolvedEndpointConfidence, ResolvedLucidLocation,
    TIMING_HISTORY_FILE, TIMING_REPORT_FILE, TimingCheckMetrics, TimingCheckType,
    TimingCheckWarning, TimingDiagnosis, TimingDiagnosisKind, TimingHistoryEntry, TimingHop,
    TimingHopKind, TimingPath, TimingPathSummary, TimingReportStage, TimingStatus, TimingSummary,
    TimingToolchain, VIVADO_TIMING_META_FILE, map_timing_endpoint, parse_icecube_timing,
    parse_nextpnr_report, parse_vivado_clock_interaction, parse_vivado_paths, parse_vivado_timing,
    parse_vivado_timing_meta, read_timing_history, record_timing_history,
    resolve_timing_with_name_map,
};
pub use timing_diagnosis::{diagnose_path, diagnose_timing_summary};
pub use timing_map::{
    NameMapResolver, apply_name_map_to_timing, compute_module_hotspots, path_hotspot_key,
};
pub use tools::{
    IceCubePaths, detect_icecube_dir, detect_vivado_dir, resolve_icecube_license,
    resolve_icecube_paths, resolve_vivado_executable, vivado_open_checkpoint_command,
};
pub use utilization::{
    ResourceUsage, UtilizationSummary, parse_icecube_utilization, parse_vivado_utilization,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildTimingStrategy {
    #[default]
    Default,
    HighEffort,
}

impl BuildTimingStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::HighEffort => "high_effort",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::HighEffort => "High Effort",
        }
    }
}

#[derive(Clone, Debug)]
pub struct BuildConfig {
    pub vivado_path: Option<PathBuf>,
    pub icecube_path: Option<PathBuf>,
    pub icecube_license: Option<PathBuf>,
    pub ice40_backend: Ice40Backend,
    pub artix7_backend: Artix7Backend,
    pub jobs: usize,
    pub timing_strategy: BuildTimingStrategy,
    pub always_save_vivado_checkpoint: bool,
    pub nextpnr_seed: Option<u64>,
}

impl Default for BuildConfig {
    fn default() -> Self {
        Self {
            vivado_path: None,
            icecube_path: None,
            icecube_license: None,
            ice40_backend: Ice40Backend::IceCube,
            artix7_backend: Artix7Backend::Vivado,
            jobs: std::thread::available_parallelism().map_or(1, usize::from),
            timing_strategy: BuildTimingStrategy::Default,
            always_save_vivado_checkpoint: false,
            nextpnr_seed: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ice40Backend {
    #[default]
    IceCube,
    OpenSource,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Artix7Backend {
    #[default]
    Vivado,
    OpenSource,
}

#[derive(Clone, Debug)]
pub struct PreparedBuild {
    pub directory: PathBuf,
    pub source_directory: PathBuf,
    pub constraint_directory: PathBuf,
    pub sources: Vec<PathBuf>,
    pub include_dirs: Vec<PathBuf>,
    pub defines: Vec<(String, String)>,
    pub board: Board,
    pub top: String,
    pub sv_top: String,
    pub script: PathBuf,
    pub translation: Translation,
    pub started_at: SystemTime,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct StagedSources {
    pub source_directory: PathBuf,
    pub sources: Vec<PathBuf>,
    pub include_dirs: Vec<PathBuf>,
    pub defines: Vec<(String, String)>,
    pub translation: Translation,
}

#[derive(Clone, Debug)]
pub struct BuildResult {
    pub prepared: PreparedBuild,
    pub status: ExitStatus,
    pub bitstream: Option<PathBuf>,
    pub timing: Option<TimingSummary>,
    pub utilization: Option<UtilizationSummary>,
}

#[derive(Debug)]
pub enum BuildError {
    Diagnostics(Vec<alchitry_diagnostics::Diagnostic>),
    Translation(Vec<alchitry_diagnostics::Diagnostic>),
    MissingBoard,
    MissingTop,
    InvalidTop(String),
    Unsupported(Vec<String>),
    MissingTool { tool: String, detail: String },
    Cancelled,
    ToolFailed { tool: String, status: ExitStatus },
    Io(std::io::Error),
}

impl fmt::Display for BuildError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Diagnostics(diagnostics) => {
                write!(
                    formatter,
                    "project has {} error(s); build was not started",
                    diagnostics.len()
                )
            }
            Self::Translation(diagnostics) => {
                write!(
                    formatter,
                    "translation has {} error(s); build was not started",
                    diagnostics.len()
                )
            }
            Self::MissingBoard => formatter.write_str("a board must be selected before building"),
            Self::MissingTop => {
                formatter.write_str("a top module must be selected before building")
            }
            Self::InvalidTop(top) => write!(formatter, "top module `{top}` was not found"),
            Self::Unsupported(items) => write!(formatter, "unsupported: {}", items.join("; ")),
            Self::MissingTool { detail, .. } => formatter.write_str(detail),
            Self::Cancelled => formatter.write_str("build was cancelled"),
            Self::ToolFailed { tool, status } => write!(formatter, "{tool} exited with {status}"),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl Error for BuildError {}

impl From<std::io::Error> for BuildError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<alchitry_toolchain::ProcessError> for BuildError {
    fn from(error: alchitry_toolchain::ProcessError) -> Self {
        match error {
            alchitry_toolchain::ProcessError::Cancelled => Self::Cancelled,
            alchitry_toolchain::ProcessError::Io(io) => Self::Io(io),
        }
    }
}

pub fn prepare(
    workspace: &mut Workspace,
    directory: impl AsRef<Path>,
) -> Result<PreparedBuild, BuildError> {
    stage::prepare(workspace, directory)
}

pub fn prepare_with_config(
    workspace: &mut Workspace,
    directory: impl AsRef<Path>,
    config: &BuildConfig,
) -> Result<PreparedBuild, BuildError> {
    stage::prepare_with_config(workspace, directory, Some(config))
}

pub fn build(
    workspace: &mut Workspace,
    directory: impl AsRef<Path>,
    config: &BuildConfig,
    cancelled: &AtomicBool,
    output: impl FnMut(&str),
) -> Result<BuildResult, BuildError> {
    let prepared = stage::prepare_with_config(workspace, directory, Some(config))?;
    run_prepared(prepared, config, cancelled, output)
}

pub fn run_prepared(
    prepared: PreparedBuild,
    config: &BuildConfig,
    cancelled: &AtomicBool,
    output: impl FnMut(&str),
) -> Result<BuildResult, BuildError> {
    runner::run_prepared(prepared, config, cancelled, output)
}

pub fn diagnostics_have_errors(diagnostics: &[alchitry_diagnostics::Diagnostic]) -> bool {
    diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error)
}

#[cfg(test)]
mod tests {
    use alchitry_diagnostics::{Diagnostic, FileId, Origin, Severity};
    use alchitry_toolchain::ProcessError;

    use super::{BuildError, diagnostics_have_errors};

    fn make_diagnostic(severity: Severity, message: &str) -> Diagnostic {
        Diagnostic {
            severity,
            code: "T0000",
            message: message.to_owned(),
            file: FileId(0),
            range: Default::default(),
            labels: Vec::new(),
            notes: Vec::new(),
            origin: Origin::Project,
        }
    }

    #[test]
    fn diagnostics_have_errors_distinguishes_errors_from_warnings() {
        assert!(!diagnostics_have_errors(&[]));
        let warning = make_diagnostic(Severity::Warning, "warn");
        assert!(!diagnostics_have_errors(std::slice::from_ref(&warning)));
        let error = make_diagnostic(Severity::Error, "err");
        assert!(diagnostics_have_errors(&[warning, error]));
    }

    #[test]
    fn from_process_error_maps_cancelled_and_io() {
        assert!(matches!(
            BuildError::from(ProcessError::Cancelled),
            BuildError::Cancelled
        ));
        let io = std::io::Error::new(std::io::ErrorKind::NotFound, "missing");
        assert!(matches!(
            BuildError::from(ProcessError::Io(io)),
            BuildError::Io(err) if err.kind() == std::io::ErrorKind::NotFound
        ));
    }

    #[test]
    fn build_error_display_formats_all_variants() {
        let diag = make_diagnostic(Severity::Error, "boom");
        assert!(
            BuildError::Diagnostics(vec![diag.clone()])
                .to_string()
                .contains("1 error(s)")
        );
        assert!(
            BuildError::Translation(vec![diag])
                .to_string()
                .contains("translation has 1 error(s)")
        );
        assert!(BuildError::MissingBoard.to_string().contains("board"));
        assert!(BuildError::MissingTop.to_string().contains("top module"));
        assert!(
            BuildError::InvalidTop("foo".to_owned())
                .to_string()
                .contains("`foo`")
        );
        assert_eq!(
            BuildError::Unsupported(vec!["a".to_owned(), "b".to_owned()]).to_string(),
            "unsupported: a; b"
        );
        assert_eq!(
            BuildError::MissingTool {
                tool: "Vivado".to_owned(),
                detail: "not found".to_owned(),
            }
            .to_string(),
            "not found"
        );
        assert!(BuildError::Cancelled.to_string().contains("cancelled"));
        assert!(
            BuildError::Io(std::io::Error::other("disk full"))
                .to_string()
                .contains("disk full")
        );
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt as _;
            let status = std::process::ExitStatus::from_raw(256);
            assert!(
                BuildError::ToolFailed {
                    tool: "Yosys".to_owned(),
                    status,
                }
                .to_string()
                .contains("Yosys exited with")
            );
        }
    }
}
