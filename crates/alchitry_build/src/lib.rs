pub mod process;
mod scripts;
mod timing;

use std::{
    collections::HashSet,
    error::Error,
    fmt, fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::atomic::AtomicBool,
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_constraints::{to_pcf, to_sdc, to_xdc};
use alchitry_diagnostics::Severity;
use alchitry_project::{Language, Workspace};
use lucid_sv::Translation;

pub use timing::{ClockTiming, TimingSummary, parse_icecube_timing, parse_vivado_timing};

#[derive(Clone, Debug)]
pub struct BuildConfig {
    pub vivado_path: Option<PathBuf>,
    pub icecube_path: Option<PathBuf>,
    pub icecube_license: Option<PathBuf>,
    pub tclsh_path: PathBuf,
    pub jobs: usize,
}

impl Default for BuildConfig {
    fn default() -> Self {
        Self {
            vivado_path: None,
            icecube_path: None,
            icecube_license: None,
            tclsh_path: PathBuf::from("tclsh"),
            jobs: std::thread::available_parallelism().map_or(1, usize::from),
        }
    }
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageTarget {
    Build,
    Simulation,
}

#[derive(Clone, Debug)]
pub struct StagedSources {
    pub source_directory: PathBuf,
    pub sources: Vec<PathBuf>,
    pub extra_toplevels: Vec<String>,
    pub translation: Translation,
}

#[derive(Clone, Debug)]
pub struct BuildResult {
    pub prepared: PreparedBuild,
    pub status: ExitStatus,
    pub bitstream: Option<PathBuf>,
    pub timing: Option<TimingSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IceCubePaths {
    pub root: PathBuf,
    pub synpwrap: PathBuf,
    pub synpwrap_dir: PathBuf,
    pub synplify_path: PathBuf,
    pub sbt_dir: PathBuf,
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
            Self::Unsupported(items) => write!(
                formatter,
                "unsupported for simulation: {}",
                items.join("; ")
            ),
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

pub fn prepare(
    workspace: &mut Workspace,
    directory: impl AsRef<Path>,
) -> Result<PreparedBuild, BuildError> {
    let directory = directory.as_ref().to_path_buf();
    let staged = stage_sources(workspace, &directory, StageTarget::Build)?;
    let inputs = workspace.build_inputs();
    let board = inputs.board.ok_or(BuildError::MissingBoard)?;
    let top = inputs.top.clone().ok_or(BuildError::MissingTop)?;
    let top_ports = workspace
        .top_ports()
        .ok_or_else(|| BuildError::InvalidTop(top.clone()))?;
    let translation = staged.translation;
    let sv_top = translation
        .name_map
        .modules
        .iter()
        .find(|module| module.lucid_module == top)
        .map(|module| module.sv_module.clone())
        .unwrap_or_else(|| top.clone());
    let source_directory = staged.source_directory;
    let constraint_directory = directory.join("constraint");
    fs::create_dir_all(&constraint_directory)?;
    let mut source_list = staged.sources;

    let mut xci_files = Vec::new();
    for core in &inputs.ip_cores {
        let Some(xci) = &core.xci else {
            continue;
        };
        let destination = source_directory
            .join("ip")
            .join(&core.name)
            .join(xci.file_name().unwrap_or_default());
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(xci, &destination)?;
        xci_files.push(destination);
    }

    let constraint_set = workspace.constraint_set();
    if board.family() == FpgaFamily::Artix7 {
        fs::write(
            constraint_directory.join("alchitry.xdc"),
            to_xdc(&constraint_set),
        )?;
    } else {
        fs::write(
            constraint_directory.join("alchitry.pcf"),
            to_pcf(&constraint_set, &top_ports),
        )?;
        fs::write(
            constraint_directory.join("alchitry.sdc"),
            to_sdc(&constraint_set),
        )?;
    }
    for file in &inputs.constraint_files {
        if let Language::NativeConstraint(_) = file.language {
            let extension = file
                .path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or("sdc");
            fs::write(
                constraint_directory.join(staged_name(file.id.0, &file.path, extension)),
                &file.text,
            )?;
        }
    }
    source_list.sort();
    xci_files.sort();
    let script = if board.family() == FpgaFamily::Artix7 {
        let script = directory.join("project.tcl");
        fs::write(
            &script,
            scripts::vivado_script(
                board,
                &sv_top,
                &source_directory,
                &constraint_directory,
                &xci_files,
            ),
        )?;
        script
    } else {
        let script = directory.join("iCEcube2_flow.tcl");
        fs::write(
            directory.join("alchitry_syn.prj"),
            scripts::icecube_project(board, &sv_top, &source_list, &constraint_directory),
        )?;
        fs::write(
            &script,
            scripts::icecube_script(board, &sv_top, &directory, &constraint_directory),
        )?;
        script
    };
    Ok(PreparedBuild {
        directory,
        source_directory,
        constraint_directory,
        board,
        top,
        sv_top,
        script,
        translation,
    })
}

pub fn stage_sources(
    workspace: &mut Workspace,
    directory: impl AsRef<Path>,
    target: StageTarget,
) -> Result<StagedSources, BuildError> {
    let simulation = target == StageTarget::Simulation;
    if simulation {
        let inouts = workspace
            .top_inout_ports()
            .into_iter()
            .map(|name| format!("top-level inout port '{name}' is not supported"))
            .collect::<Vec<_>>();
        if !inouts.is_empty() {
            return Err(BuildError::Unsupported(inouts));
        }
    }

    let diagnostics = workspace.diagnostics();
    let errors = diagnostics
        .into_iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect::<Vec<_>>();
    if !errors.is_empty() {
        return Err(BuildError::Diagnostics(errors));
    }

    let inputs = workspace.build_inputs();
    let options = lucid_sv::TranslateOptions { simulation };
    let translation = workspace.translate_with(&options);
    let errors = translation
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .cloned()
        .collect::<Vec<_>>();
    if !errors.is_empty() {
        return Err(BuildError::Translation(errors));
    }

    let directory = directory.as_ref();
    let source_directory = directory.join("source");
    fs::create_dir_all(&source_directory)?;
    let mut sources = Vec::new();
    for file in &inputs.source_files {
        if file.language == Language::Lucid {
            continue;
        }
        let extension = file
            .path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("sv");
        let destination = source_directory.join(staged_name(file.id.0, &file.path, extension));
        fs::write(&destination, &file.text)?;
        sources.push(destination);
    }

    let mut extra_toplevels = Vec::new();
    if simulation {
        let instances = workspace.instantiated_modules();
        let instantiated = instances
            .iter()
            .map(|(name, _, _)| name.clone())
            .collect::<HashSet<_>>();
        let mut unsupported = instances
            .iter()
            .filter(|(name, _, _)| unsupported_clock_primitive(name))
            .map(|(name, _, _)| format!("clock-generation primitive '{name}'"))
            .collect::<Vec<_>>();

        for (index, core) in inputs.ip_cores.iter().enumerate() {
            let module_names = core
                .stub
                .map(|stub| workspace.sv_module_names(stub))
                .unwrap_or_default();
            let is_instantiated = instantiated.contains(&core.name)
                || module_names.iter().any(|name| instantiated.contains(name));
            if !is_instantiated {
                continue;
            }
            let is_unsupported_ip = core.name.starts_with("clk_wiz")
                || core.name.starts_with("mig_")
                || module_names
                    .iter()
                    .any(|name| name.starts_with("clk_wiz") || name.starts_with("mig_"));
            if is_unsupported_ip {
                unsupported.push(format!(
                    "IP core '{}' does not have a supported simulation model",
                    core.name
                ));
                continue;
            }
            if core.sim_sources.is_empty() {
                unsupported.push(format!(
                    "instantiated IP core '{}' has no simulation netlist",
                    core.name
                ));
                continue;
            }
            for (source_index, source) in core.sim_sources.iter().enumerate() {
                let extension = source
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .unwrap_or("v");
                let id = (index as u32 + 1) * 100_000 + source_index as u32;
                let destination = source_directory.join(staged_name(id, source, extension));
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(source, &destination)?;
                sources.push(destination);
            }
        }

        if !unsupported.is_empty() {
            unsupported.sort();
            unsupported.dedup();
            return Err(BuildError::Unsupported(unsupported));
        }

        for (index, (file_name, text)) in workspace
            .primitive_models(
                &instances
                    .iter()
                    .map(|(name, _, _)| name.clone())
                    .collect::<Vec<_>>(),
            )
            .into_iter()
            .enumerate()
        {
            let path = PathBuf::from(&file_name);
            let extension = path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or("v");
            let destination =
                source_directory.join(staged_name(900_000 + index as u32, &path, extension));
            fs::write(&destination, text)?;
            if file_name == "glbl.v" {
                extra_toplevels.push("glbl".to_owned());
            }
            sources.push(destination);
        }
    }

    for generated in &translation.files {
        let destination = source_directory.join(&generated.name);
        fs::write(&destination, &generated.text)?;
        sources.push(destination);
    }
    let name_map = translation
        .name_map_json()
        .map_err(|error| BuildError::Io(std::io::Error::other(error.to_string())))?;
    fs::write(source_directory.join("name_map.json"), name_map)?;

    Ok(StagedSources {
        source_directory,
        sources,
        extra_toplevels,
        translation,
    })
}

fn unsupported_clock_primitive(name: &str) -> bool {
    matches!(
        name,
        "PLLE2_BASE"
            | "PLLE2_ADV"
            | "MMCME2_BASE"
            | "MMCME2_ADV"
            | "SB_PLL40_CORE"
            | "SB_PLL40_PAD"
            | "SB_PLL40_2F_CORE"
            | "SB_PLL40_2_PAD"
    )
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
    mut output: impl FnMut(&str),
) -> Result<BuildResult, BuildError> {
    let status = if prepared.board.family() == FpgaFamily::Artix7 {
        let vivado = resolve_vivado_executable(config.vivado_path.as_deref())?;
        let mut command = Command::new(&vivado);
        command
            .args(["-nojournal", "-nolog", "-mode", "batch", "-source"])
            .arg(&prepared.script)
            .current_dir(&prepared.directory);
        run_tool(&mut command, "Vivado", &vivado, cancelled, &mut output)?
    } else {
        let icecube = resolve_icecube_paths(config.icecube_path.as_deref())?;
        let license = resolve_icecube_license(config.icecube_license.as_deref())?;
        let tclsh = resolve_tclsh(&config.tclsh_path)?;

        let mut synthesis = Command::new(&icecube.synpwrap);
        synthesis
            .arg("-prj")
            .arg(prepared.directory.join("alchitry_syn.prj"))
            .current_dir(&prepared.directory)
            .env("SYNPLIFY_PATH", &icecube.synplify_path)
            .env("SBT_DIR", &icecube.sbt_dir);
        if let Some(license) = &license {
            synthesis.env("LM_LICENSE_FILE", license);
        }
        #[cfg(not(windows))]
        {
            let mut library_paths = vec![icecube.synpwrap_dir.clone()];
            if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH") {
                library_paths.extend(std::env::split_paths(&existing));
            }
            synthesis.env(
                "LD_LIBRARY_PATH",
                std::env::join_paths(library_paths)
                    .map_err(|error| BuildError::Io(std::io::Error::other(error.to_string())))?,
            );
        }
        let synthesis_status = run_tool(
            &mut synthesis,
            "iCEcube2 synthesis",
            &icecube.synpwrap,
            cancelled,
            &mut output,
        )?;
        if !synthesis_status.success() {
            return Err(BuildError::ToolFailed {
                tool: "iCEcube2 synthesis".to_owned(),
                status: synthesis_status,
            });
        }
        let mut flow = Command::new(&tclsh);
        flow.arg(&prepared.script)
            .current_dir(&prepared.directory)
            .env("SYNPLIFY_PATH", &icecube.synplify_path)
            .env("SBT_DIR", &icecube.sbt_dir);
        if let Some(license) = &license {
            flow.env("LM_LICENSE_FILE", license);
        }
        run_tool(&mut flow, "tclsh", &tclsh, cancelled, &mut output)?
    };
    if !status.success() {
        return Err(BuildError::ToolFailed {
            tool: if prepared.board.family() == FpgaFamily::Artix7 {
                "Vivado"
            } else {
                "iCEcube2"
            }
            .to_owned(),
            status,
        });
    }
    let report = find_timing_report(&prepared.directory);
    let timing = report
        .as_ref()
        .and_then(|path| fs::read_to_string(path).ok())
        .map(|text| {
            if prepared.board.family() == FpgaFamily::Artix7 {
                parse_vivado_timing(&text)
            } else {
                parse_icecube_timing(&text)
            }
        });
    let board_bin_destination = prepared
        .directory
        .join(format!("{}.bin", sanitized_board_name(prepared.board)));
    let bitstream = find_bitstream(&prepared, &board_bin_destination)
        .map(|bitstream| {
            if bitstream
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("bin"))
            {
                if bitstream != board_bin_destination {
                    fs::copy(&bitstream, &board_bin_destination)?;
                }
                Ok::<PathBuf, BuildError>(board_bin_destination)
            } else {
                Ok::<PathBuf, BuildError>(bitstream)
            }
        })
        .transpose()?;
    Ok(BuildResult {
        prepared,
        status,
        bitstream,
        timing,
    })
}

fn staged_name(id: u32, path: &Path, fallback_extension: &str) -> String {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("source");
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or(fallback_extension);
    let safe_stem = stem
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("{id}_{safe_stem}.{extension}")
}

fn run_tool(
    command: &mut Command,
    tool: &str,
    executable: &Path,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    process::run(command, cancelled, output).map_err(|error| match error {
        BuildError::Io(io_error) if io_error.kind() == std::io::ErrorKind::NotFound => {
            BuildError::MissingTool {
                tool: tool.to_owned(),
                detail: format!(
                    "Could not start {tool} at `{}`: {io_error}",
                    executable.display()
                ),
            }
        }
        other => other,
    })
}

fn vivado_executable_name() -> &'static str {
    if cfg!(windows) {
        "vivado.bat"
    } else {
        "vivado"
    }
}

fn vivado_exe_under_dir(path: &Path) -> Option<PathBuf> {
    let exe = vivado_executable_name();
    let direct = path.join("bin").join(exe);
    if direct.is_file() {
        return Some(direct);
    }
    let nested = path.join("Vivado").join("bin").join(exe);
    if nested.is_file() {
        return Some(nested);
    }
    let mut subdirs = fs::read_dir(path)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|entry| entry.is_dir())
        .collect::<Vec<_>>();
    subdirs.sort();
    for subdir in subdirs.into_iter().rev() {
        let candidate = subdir.join("bin").join(exe);
        if candidate.is_file() {
            return Some(candidate);
        }
        let nested_candidate = subdir.join("Vivado").join("bin").join(exe);
        if nested_candidate.is_file() {
            return Some(nested_candidate);
        }
    }
    None
}

pub fn detect_vivado_dir() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = if cfg!(windows) {
        vec![
            PathBuf::from(r"C:\Xilinx\Vivado"),
            PathBuf::from(r"C:\Xilinx"),
        ]
    } else {
        let mut paths = vec![
            PathBuf::from("/opt/Xilinx/Vivado"),
            PathBuf::from("/opt/Xilinx"),
            PathBuf::from("/tools/Xilinx/Vivado"),
            PathBuf::from("/tools/Xilinx"),
        ];
        if let Some(home) = home_dir() {
            paths.push(home.join("Xilinx").join("Vivado"));
            paths.push(home.join("Xilinx"));
        }
        paths
    };
    for candidate in candidates {
        if let Some(exe) = vivado_exe_under_dir(&candidate) {
            return exe.parent().and_then(Path::parent).map(Path::to_path_buf);
        }
    }
    None
}

pub fn resolve_vivado_executable(configured: Option<&Path>) -> Result<PathBuf, BuildError> {
    let exe_name = vivado_executable_name();
    if let Some(path) = configured.filter(|path| !path.as_os_str().is_empty()) {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        if let Some(exe) = vivado_exe_under_dir(path) {
            return Ok(exe);
        }
        return Err(BuildError::MissingTool {
            tool: "Vivado".to_owned(),
            detail: format!(
                "Vivado executable (`{exe_name}`) was not found under `{}`. Configure the Vivado location in Settings.",
                path.display()
            ),
        });
    }
    if let Some(found) = find_in_path(Path::new(exe_name)) {
        return Ok(found);
    }
    if let Some(dir) = detect_vivado_dir()
        && let Some(exe) = vivado_exe_under_dir(&dir)
    {
        return Ok(exe);
    }
    Err(BuildError::MissingTool {
        tool: "Vivado".to_owned(),
        detail: format!(
            "Vivado location is not configured and `{exe_name}` was not found in PATH or standard install directories. Configure the Vivado location in Settings (or pass `--vivado`)."
        ),
    })
}

fn icecube_synpwrap_rel_dir() -> &'static Path {
    if cfg!(windows) {
        Path::new("sbt_backend/bin/win32/opt/synpwrap")
    } else {
        Path::new("sbt_backend/bin/linux/opt/synpwrap")
    }
}

fn icecube_synpwrap_exe_name() -> &'static str {
    if cfg!(windows) {
        "synpwrap.exe"
    } else {
        "synpwrap"
    }
}

fn validate_icecube_root(root: &Path) -> Option<IceCubePaths> {
    let synpwrap_dir = root.join(icecube_synpwrap_rel_dir());
    let synpwrap = synpwrap_dir.join(icecube_synpwrap_exe_name());
    let synplify_path = root.join("synpbase");
    let sbt_dir = root.join("sbt_backend");
    if synpwrap.is_file() && synplify_path.is_dir() && sbt_dir.is_dir() {
        Some(IceCubePaths {
            root: root.to_path_buf(),
            synpwrap,
            synpwrap_dir,
            synplify_path,
            sbt_dir,
        })
    } else {
        None
    }
}

pub fn detect_icecube_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if cfg!(windows) {
        candidates.push(PathBuf::from(r"C:\lscc\iCEcube2.2020.12"));
        if let Ok(entries) = fs::read_dir(r"C:\lscc") {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    candidates.push(entry.path());
                }
            }
        }
    } else {
        candidates.push(PathBuf::from("/opt/lattice/iCEcube2.2020.12"));
        for parent in [
            Some(PathBuf::from("/opt/lattice")),
            Some(PathBuf::from("/opt/lscc")),
            home_dir().map(|home| home.join("lscc")),
        ]
        .into_iter()
        .flatten()
        {
            if let Ok(entries) = fs::read_dir(parent) {
                for entry in entries.flatten() {
                    if entry.path().is_dir() {
                        candidates.push(entry.path());
                    }
                }
            }
        }
    }
    candidates
        .into_iter()
        .find_map(|candidate| validate_icecube_root(&candidate).map(|paths| paths.root))
}

pub fn resolve_icecube_paths(configured: Option<&Path>) -> Result<IceCubePaths, BuildError> {
    if let Some(path) = configured.filter(|path| !path.as_os_str().is_empty()) {
        if let Some(paths) = validate_icecube_root(path) {
            return Ok(paths);
        }
        if path.is_file() {
            let mut cursor = path.parent();
            while let Some(dir) = cursor {
                if let Some(paths) = validate_icecube_root(dir) {
                    return Ok(paths);
                }
                cursor = dir.parent();
            }
        }
        return Err(BuildError::MissingTool {
            tool: "iCEcube2".to_owned(),
            detail: format!(
                "iCEcube2 (`{}`) was not found under `{}`. Configure the iCEcube2 location in Settings.",
                icecube_synpwrap_rel_dir()
                    .join(icecube_synpwrap_exe_name())
                    .display(),
                path.display()
            ),
        });
    }
    if let Some(detected) = detect_icecube_dir()
        && let Some(paths) = validate_icecube_root(&detected)
    {
        return Ok(paths);
    }
    Err(BuildError::MissingTool {
        tool: "iCEcube2".to_owned(),
        detail: "iCEcube2 location is not configured and no installation was found in standard directories. Configure the iCEcube2 location in Settings (or pass `--icecube`).".to_owned(),
    })
}

pub fn resolve_icecube_license(configured: Option<&Path>) -> Result<Option<PathBuf>, BuildError> {
    if let Some(path) = configured.filter(|path| !path.as_os_str().is_empty()) {
        if path.is_file() {
            return Ok(Some(path.to_path_buf()));
        }
        return Err(BuildError::MissingTool {
            tool: "iCEcube2 license".to_owned(),
            detail: format!(
                "iCEcube2 license file was not found at `{}`. Check the license file path in Settings.",
                path.display()
            ),
        });
    }
    if std::env::var_os("LM_LICENSE_FILE").is_some_and(|value| !value.is_empty()) {
        return Ok(None);
    }
    Err(BuildError::MissingTool {
        tool: "iCEcube2 license".to_owned(),
        detail: "iCEcube2 license file is not configured. Set the iCEcube2 license file in Settings (or `LM_LICENSE_FILE` / `--icecube-license`).".to_owned(),
    })
}

pub fn resolve_tclsh(configured: &Path) -> Result<PathBuf, BuildError> {
    if configured.as_os_str().is_empty() {
        return resolve_tclsh(Path::new("tclsh"));
    }
    if configured.components().count() > 1 || configured.is_absolute() {
        if configured.is_file() {
            return Ok(configured.to_path_buf());
        }
        return Err(BuildError::MissingTool {
            tool: "tclsh".to_owned(),
            detail: format!(
                "Tcl interpreter `{}` was not found. Configure a valid `tclsh` path in Settings.",
                configured.display()
            ),
        });
    }
    if let Some(found) = find_in_path(configured) {
        return Ok(found);
    }
    Err(BuildError::MissingTool {
        tool: "tclsh".to_owned(),
        detail: format!(
            "Tcl interpreter `{}` was not found in PATH. Install Tcl (`tclsh`) or configure its path in Settings.",
            configured.display()
        ),
    })
}

fn find_in_path(command: &Path) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path_var) {
        let candidate = directory.join(command);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        if command.extension().is_none() {
            let pathext = std::env::var_os("PATHEXT")
                .unwrap_or_else(|| std::ffi::OsString::from(".COM;.EXE;.BAT;.CMD"));
            for extension in pathext.to_string_lossy().split(';') {
                let extension = extension.trim().trim_start_matches('.');
                if extension.is_empty() {
                    continue;
                }
                let candidate = directory.join(command).with_extension(extension);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn sanitized_board_name(board: Board) -> String {
    board
        .name()
        .to_ascii_lowercase()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn find_timing_report(directory: &Path) -> Option<PathBuf> {
    find_file(directory, |name| {
        name == "timing_summary_routed.rpt"
            || name.ends_with("_timing_summary_routed.rpt")
            || name.ends_with(".srr")
    })
}

fn find_bitstream(prepared: &PreparedBuild, board_bin_destination: &Path) -> Option<PathBuf> {
    if prepared.board.family() == FpgaFamily::Artix7 {
        for candidate in [
            prepared.directory.join("alchitry.bin"),
            prepared.directory.join("alchitry.bit"),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    } else {
        let bitmap = prepared
            .directory
            .join("alchitry_imp")
            .join("sbt")
            .join("outputs")
            .join("bitmap")
            .join(format!("{}_bitmap.bin", prepared.sv_top));
        if bitmap.is_file() {
            return Some(bitmap);
        }
    }
    find_file_path(&prepared.directory, |path| {
        path != board_bin_destination
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".bit") || name.ends_with(".bin"))
    })
}

fn find_file(directory: &Path, predicate: impl Fn(&str) -> bool) -> Option<PathBuf> {
    find_file_path(directory, |path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(&predicate)
    })
}

fn find_file_path(directory: &Path, predicate: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut pending = vec![directory.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let mut entries = fs::read_dir(directory)
            .ok()?
            .filter_map(Result::ok)
            .collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.path());
        for entry in entries {
            let path = entry.path();
            if entry.file_type().ok()?.is_dir() {
                pending.push(path);
            } else if predicate(&path) {
                return Some(path);
            }
        }
    }
    None
}

pub fn diagnostics_have_errors(diagnostics: &[alchitry_diagnostics::Diagnostic]) -> bool {
    diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_boards::Board;
    use alchitry_project::{FileRole, Workspace};

    use super::{BuildError, StageTarget, prepare, stage_sources};

    #[test]
    fn prepare_stages_translated_sources_constraints_and_name_map() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file("top.luc", "module top () {}\n", FileRole::Source)
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        workspace.set_board(Some(Board::Au));
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("build-stage-test-{}", std::process::id()));

        let prepared = prepare(&mut workspace, &directory).unwrap();

        assert_eq!(prepared.sv_top, "top");
        assert!(prepared.source_directory.join("top.sv").is_file());
        assert!(prepared.source_directory.join("name_map.json").is_file());
        assert!(prepared.constraint_directory.join("alchitry.xdc").is_file());
        assert!(prepared.script.is_file());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn prepare_refuses_a_project_with_semantic_errors() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "top.luc",
                "module top (output result) {\n    always {\n        result = missing\n    }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        workspace.set_board(Some(Board::Au));
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("build-error-test-{}", std::process::id()));

        let error = prepare(&mut workspace, &directory).unwrap_err();

        assert!(matches!(error, BuildError::Diagnostics(_)));
        assert!(!directory.exists());
    }

    #[test]
    fn simulation_staging_enables_is_sim_and_includes_only_required_primitives() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "top.luc",
                "module top (input data, output positive, output negative, output simulation) {\n    OBUFDS buffer (.I(data), .O(positive), .OB(negative))\n    always {\n        simulation = $is_sim()\n    }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("sim-stage-test-{}", std::process::id()));

        let staged = stage_sources(&mut workspace, &directory, StageTarget::Simulation).unwrap();

        let translated = staged
            .translation
            .files
            .iter()
            .find(|file| file.name == "top.sv")
            .unwrap();
        assert!(translated.text.contains("simulation = 1'b1"));
        assert!(staged.sources.iter().any(|source| {
            source
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains("OBUFDS"))
        }));
        assert!(staged.extra_toplevels.contains(&"glbl".to_owned()));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn simulation_staging_rejects_top_level_inouts() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file("top.luc", "module top (inout io) {}\n", FileRole::Source)
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("sim-inout-test-{}", std::process::id()));

        let error = stage_sources(&mut workspace, &directory, StageTarget::Simulation).unwrap_err();

        assert!(
            error.to_string().contains("top-level inout port 'io'"),
            "{error:?}"
        );
    }

    #[test]
    fn simulation_staging_uses_ip_simulation_netlists_instead_of_stubs() {
        use alchitry_library::ComponentLibrary;

        let project_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("sim-ip-stage-test-{}", std::process::id()));
        let ip_directory = project_root.join("ip");
        std::fs::create_dir_all(&ip_directory).unwrap();
        std::fs::write(
            ip_directory.join("simple_ip.sv"),
            "module simple_ip(input logic a, output logic y); assign y = a; endmodule\n",
        )
        .unwrap();
        std::fs::write(
            ip_directory.join("simple_core.xci"),
            r#"{"vlnv":"vendor:library:simple_ip:1.0"}"#,
        )
        .unwrap();
        std::fs::write(
            ip_directory.join("simple_core_sim_netlist.v"),
            "module simple_ip(input a, output y); assign y = ~a; endmodule\n",
        )
        .unwrap();
        let mut workspace = Workspace::new();
        workspace.load_project(
            project_root.join("project.alp"),
            r#"{"project":{"type":"V1.3","projectName":"Simulation IP","top":"top","sourceFiles":[{"file":{"type":"StringFile","path":"top.luc","content":"module top (input data, output result) {\n    simple_ip instance (.a(data), .y(result))\n}\n"}}],"ipCores":[{"name":"simple_core","stub":{"type":"DiskFile","path":"ip/simple_ip.sv"},"files":[{"path":"ip/simple_core.xci"}]}]}}"#,
            &ComponentLibrary::default(),
        );

        let staged = stage_sources(
            &mut workspace,
            project_root.join("build"),
            StageTarget::Simulation,
        )
        .unwrap();

        let staged_text = staged
            .sources
            .iter()
            .map(|source| std::fs::read_to_string(source).unwrap_or_default())
            .collect::<String>();
        assert!(staged_text.contains("assign y = ~a"));
        assert!(!staged_text.contains("assign y = a;"));
        assert!(staged.sources.iter().any(|source| {
            source
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains("simple_core_sim_netlist"))
        }));
        std::fs::remove_dir_all(project_root).unwrap();
    }

    #[test]
    fn resolves_vivado_from_install_parent_and_reports_missing_explicit_path() {
        let root =
            std::env::temp_dir().join(format!("build-vivado-resolve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let exe_path = root
            .join("2025.2")
            .join("Vivado")
            .join("bin")
            .join(super::vivado_executable_name());
        std::fs::create_dir_all(exe_path.parent().unwrap()).unwrap();
        std::fs::write(&exe_path, "").unwrap();

        assert_eq!(
            super::resolve_vivado_executable(Some(&root.join("2025.2").join("Vivado"))).unwrap(),
            exe_path
        );
        assert_eq!(
            super::resolve_vivado_executable(Some(&root.join("2025.2"))).unwrap(),
            exe_path
        );
        assert_eq!(
            super::resolve_vivado_executable(Some(&root)).unwrap(),
            exe_path
        );

        let missing = root.join("missing");
        let error = super::resolve_vivado_executable(Some(&missing)).unwrap_err();
        assert!(matches!(error, BuildError::MissingTool { .. }));
        assert!(error.to_string().contains("Vivado"));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolves_icecube_layout_and_license_and_reports_missing_explicit_path() {
        let root =
            std::env::temp_dir().join(format!("build-icecube-resolve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let synpwrap = root
            .join(super::icecube_synpwrap_rel_dir())
            .join(super::icecube_synpwrap_exe_name());
        std::fs::create_dir_all(synpwrap.parent().unwrap()).unwrap();
        std::fs::write(&synpwrap, "").unwrap();
        std::fs::create_dir_all(root.join("synpbase")).unwrap();
        let license = root.join("license.dat");
        std::fs::write(&license, "FEATURE").unwrap();

        let paths = super::resolve_icecube_paths(Some(&root)).unwrap();
        assert_eq!(paths.synpwrap, synpwrap);
        assert_eq!(paths.synplify_path, root.join("synpbase"));
        assert_eq!(paths.sbt_dir, root.join("sbt_backend"));
        assert_eq!(
            super::resolve_icecube_license(Some(&license)).unwrap(),
            Some(license.clone())
        );

        let missing_dir = root.join("missing");
        assert!(matches!(
            super::resolve_icecube_paths(Some(&missing_dir)),
            Err(BuildError::MissingTool { .. })
        ));
        assert!(matches!(
            super::resolve_icecube_license(Some(&missing_dir.join("missing.dat"))),
            Err(BuildError::MissingTool { .. })
        ));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finds_timing_reports_and_prefers_fresh_icecube_bitmap_over_board_copy() {
        let root = std::env::temp_dir().join(format!("build-artifacts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bitmap_dir = root
            .join("alchitry_imp")
            .join("sbt")
            .join("outputs")
            .join("bitmap");
        std::fs::create_dir_all(&bitmap_dir).unwrap();
        let fresh_bitmap = bitmap_dir.join("alchitry_top_bitmap.bin");
        let stale_copy = root.join("alchitry_cu.bin");
        let timing = root.join("timing_summary_routed.rpt");
        std::fs::write(&fresh_bitmap, "new").unwrap();
        std::fs::write(&stale_copy, "old").unwrap();
        std::fs::write(&timing, "WNS(ns): 0.1 TNS(ns): 0.0").unwrap();

        let prepared = super::PreparedBuild {
            directory: root.clone(),
            source_directory: root.join("source"),
            constraint_directory: root.join("constraint"),
            board: Board::Cu,
            top: "alchitry_top".to_owned(),
            sv_top: "alchitry_top".to_owned(),
            script: root.join("iCEcube2_flow.tcl"),
            translation: lucid_sv::Translation {
                files: Vec::new(),
                name_map: lucid_sv::NameMap::default(),
                diagnostics: Vec::new(),
            },
        };
        assert_eq!(
            super::find_bitstream(&prepared, &stale_copy),
            Some(fresh_bitmap)
        );
        assert_eq!(super::find_timing_report(&root), Some(timing));

        std::fs::remove_dir_all(root).unwrap();
    }
}
