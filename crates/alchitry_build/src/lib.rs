mod freshness;
mod icecube;
mod icestorm;
mod ip;
mod runner;
mod scripts;
mod stage;
mod timing;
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

pub use freshness::{BitstreamStatus, bitstream_status, is_bitstream_stale};
pub use ip::{
    create_ip_project_script, generate_mig_core, initialize_template_ip_cores, ip_project_file,
    ip_regeneration_script, mig_core_script, open_ip_catalog, regenerate_ip_cores,
    render_initial_ip_script,
};
pub use runner::{BuildReports, board_bin_path, read_build_reports};
pub use stage::stage_sources;
pub use timing::{
    ClockTiming, TimingSummary, parse_icecube_timing, parse_nextpnr_report, parse_vivado_timing,
};
pub use tools::{
    IceCubePaths, detect_icecube_dir, detect_vivado_dir, resolve_icecube_license,
    resolve_icecube_paths, resolve_vivado_executable,
};
pub use utilization::{
    ResourceUsage, UtilizationSummary, parse_icecube_utilization, parse_vivado_utilization,
};

#[derive(Clone, Debug)]
pub struct BuildConfig {
    pub vivado_path: Option<PathBuf>,
    pub icecube_path: Option<PathBuf>,
    pub icecube_license: Option<PathBuf>,
    pub ice40_backend: Ice40Backend,
    pub artix7_backend: Artix7Backend,
    pub jobs: usize,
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
    pub board: Board,
    pub top: String,
    pub sv_top: String,
    pub script: PathBuf,
    pub translation: Translation,
    pub started_at: SystemTime,
}

#[derive(Clone, Debug)]
pub struct StagedSources {
    pub source_directory: PathBuf,
    pub sources: Vec<PathBuf>,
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

pub fn build(
    workspace: &mut Workspace,
    directory: impl AsRef<Path>,
    config: &BuildConfig,
    cancelled: &AtomicBool,
    output: impl FnMut(&str),
) -> Result<BuildResult, BuildError> {
    let prepared = prepare(workspace, directory)?;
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
