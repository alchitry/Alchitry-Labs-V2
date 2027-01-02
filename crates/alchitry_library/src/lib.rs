use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[cfg(feature = "sim-models")]
use std::io::Read as _;

use alchitry_boards::{BOARDS, Board, FpgaFamily};
#[cfg(feature = "sim-models")]
use flate2::read::GzDecoder;
use include_dir::{Dir, DirEntry, include_dir};
use serde::Deserialize;

mod catalog;

pub use catalog::LibraryComponent;

#[cfg(feature = "sim-models")]
include!(concat!(env!("OUT_DIR"), "/primitive_models.rs"));

static COMPONENTS: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/library/components");
static PROJECTS: Dir<'static> = include_dir!("$OUT_DIR/projects");
const XILINX_STUBS: &str = include_str!("../library/primitives/xilinx_7series/stubs.v");
const ICE40_STUBS: &str = include_str!("../library/primitives/ice40/stubs.v");
#[cfg(feature = "sim-models")]
const ICE40_MODELS: &str = include_str!("../library/primitives/ice40/cells_sim.v");

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComponentSource {
    Builtin,
    Directory(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComponentOrigin {
    Builtin,
    Directory(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component {
    pub path: String,
    pub name: String,
    pub description: String,
    pub supported_boards: Vec<String>,
    pub internal: bool,
    pub text: String,
    pub origin: ComponentOrigin,
}

impl Component {
    pub fn supports_board(&self, board: Board) -> bool {
        self.supported_boards.is_empty()
            || self
                .supported_boards
                .iter()
                .any(|scope| resolve_board_names(std::slice::from_ref(scope)).contains(&board))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentLibrary {
    sources: Vec<ComponentSource>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Metadata {
    name: Option<String>,
    description: Option<String>,
    #[serde(default, rename = "supportedBoards")]
    supported_boards: Vec<String>,
    #[serde(default)]
    internal: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, Deserialize)]
pub enum TemplateLanguage {
    #[default]
    Lucid,
    SystemVerilog,
}

impl TemplateLanguage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lucid => "lucid",
            Self::SystemVerilog => "systemverilog",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Lucid => "Lucid",
            Self::SystemVerilog => "SystemVerilog",
        }
    }
}

impl std::fmt::Display for TemplateLanguage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    pub id: String,
    pub name: String,
    pub description: String,
    pub language: TemplateLanguage,
    pub compatible_boards: Vec<Board>,
    pub priority: i64,
    pub requires_mig: bool,
}

#[derive(Debug)]
pub enum TemplateError {
    Io(io::Error),
    InvalidTemplate { id: String, message: String },
    UnknownTemplate(String),
    IncompatibleBoard { template: String, board: Board },
    InvalidName(String),
    DestinationExists(PathBuf),
}

impl std::fmt::Display for TemplateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "{error}"),
            Self::InvalidTemplate { id, message } => {
                write!(formatter, "Template {id:?} is invalid: {message}")
            }
            Self::UnknownTemplate(id) => write!(formatter, "Unknown project template {id:?}."),
            Self::IncompatibleBoard { template, board } => write!(
                formatter,
                "Template {template:?} is not compatible with {board}."
            ),
            Self::InvalidName(name) => write!(formatter, "Invalid project name {name:?}."),
            Self::DestinationExists(path) => {
                write!(
                    formatter,
                    "Project destination {} already exists.",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for TemplateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for TemplateError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl Default for ComponentLibrary {
    fn default() -> Self {
        Self {
            sources: vec![ComponentSource::Builtin],
        }
    }
}

impl ComponentLibrary {
    pub fn new(user_directories: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            sources: std::iter::once(ComponentSource::Builtin)
                .chain(user_directories.into_iter().map(ComponentSource::Directory))
                .collect(),
        }
    }

    pub fn from_sources(sources: Vec<ComponentSource>) -> Self {
        Self { sources }
    }

    pub fn sources(&self) -> &[ComponentSource] {
        &self.sources
    }

    pub fn component_directories(&self) -> Vec<PathBuf> {
        self.sources
            .iter()
            .filter_map(|source| match source {
                ComponentSource::Builtin => None,
                ComponentSource::Directory(directory) => {
                    Some(effective_component_directory(directory))
                }
            })
            .collect()
    }

    pub fn find(&self, requested: &str) -> Option<Component> {
        let requested_raw = normalize_requested_path_raw(requested)?;
        let requested_snake = normalize_requested_path(requested)?;
        if let Some(component) = primitive_component(&requested_snake) {
            return Some(component);
        }
        for source in &self.sources {
            match source {
                ComponentSource::Builtin => {
                    for (path, bytes) in builtin_files() {
                        if (matches_component_path(path, &requested_raw)
                            || matches_component_path(path, &requested_snake))
                            && let Some(component) =
                                component_from_bytes(path, bytes, ComponentOrigin::Builtin)
                        {
                            return Some(component);
                        }
                    }
                }
                ComponentSource::Directory(directory) => {
                    let root = effective_component_directory(directory);
                    for candidate in [&requested_raw, &requested_snake] {
                        if candidate.contains('/') {
                            let direct = root.join(candidate);
                            if direct.is_file()
                                && is_component_file(&direct)
                                && let Ok(bytes) = fs::read(&direct)
                            {
                                let virtual_path = direct.to_string_lossy().into_owned();
                                if let Some(component) = component_from_bytes(
                                    &virtual_path,
                                    &bytes,
                                    ComponentOrigin::Directory(root.clone()),
                                ) {
                                    return Some(component);
                                }
                            }
                        }
                    }
                    let mut candidates = Vec::new();
                    collect_directory(&root, &root, &mut candidates);
                    candidates.sort_by(|left, right| left.0.cmp(&right.0));
                    for (relative, path) in candidates {
                        if !matches_component_path(&relative, &requested_raw)
                            && !matches_component_path(&relative, &requested_snake)
                        {
                            continue;
                        }
                        let Ok(bytes) = fs::read(&path) else {
                            continue;
                        };
                        let virtual_path = path.to_string_lossy().into_owned();
                        if let Some(component) = component_from_bytes(
                            &virtual_path,
                            &bytes,
                            ComponentOrigin::Directory(root.clone()),
                        ) {
                            return Some(component);
                        }
                    }
                }
            }
        }
        None
    }

    pub fn list(&self) -> Vec<Component> {
        let mut components = Vec::new();
        for source in &self.sources {
            match source {
                ComponentSource::Builtin => {
                    components.extend(builtin_files().iter().filter_map(|(path, bytes)| {
                        component_from_bytes(path, bytes, ComponentOrigin::Builtin)
                    }));
                }
                ComponentSource::Directory(directory) => {
                    let root = effective_component_directory(directory);
                    let mut candidates = Vec::new();
                    collect_directory(&root, &root, &mut candidates);
                    candidates.sort_by(|left, right| left.0.cmp(&right.0));
                    for (_, path) in candidates {
                        let Ok(bytes) = fs::read(&path) else {
                            continue;
                        };
                        if let Some(component) = component_from_bytes(
                            &path.to_string_lossy(),
                            &bytes,
                            ComponentOrigin::Directory(root.clone()),
                        ) {
                            components.push(component);
                        }
                    }
                }
            }
        }
        components
    }

    pub fn primitive_stubs(&self, family: Option<FpgaFamily>) -> Vec<Component> {
        let mut stubs = Vec::new();
        if family.is_none() || family == Some(FpgaFamily::Artix7) {
            stubs.push(
                primitive_component("primitives/xilinx_7series/stubs.v")
                    .expect("embedded Xilinx stubs are valid UTF-8"),
            );
        }
        if family.is_none() || family == Some(FpgaFamily::Ice40) {
            stubs.push(
                primitive_component("primitives/ice40/stubs.v")
                    .expect("embedded iCE40 stubs are valid UTF-8"),
            );
        }
        stubs
    }

    #[cfg(feature = "sim-models")]
    pub fn primitive_model(&self, family: FpgaFamily, module: &str) -> Option<String> {
        match family {
            FpgaFamily::Artix7 => decode_xilinx_model(module),
            FpgaFamily::Ice40 if module.starts_with("SB_") => Some(ICE40_MODELS.to_owned()),
            FpgaFamily::Ice40 => None,
        }
    }

    #[cfg(feature = "sim-models")]
    pub fn primitive_models(
        &self,
        family: Option<FpgaFamily>,
        modules: &[String],
    ) -> Vec<(String, String)> {
        let xilinx_names = XILINX_MODELS
            .iter()
            .map(|(name, _)| *name)
            .collect::<std::collections::HashSet<_>>();
        let want_xilinx = family == Some(FpgaFamily::Artix7)
            || (family.is_none()
                && modules
                    .iter()
                    .any(|name| xilinx_names.contains(name.as_str())));
        let want_ice40 = family == Some(FpgaFamily::Ice40)
            || (family.is_none() && modules.iter().any(|name| name.starts_with("SB_")));
        let mut result = Vec::new();

        if want_xilinx {
            let mut pending = modules
                .iter()
                .filter(|name| xilinx_names.contains(name.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            pending.push("glbl".to_owned());
            let mut included = std::collections::HashSet::new();
            while let Some(name) = pending.pop() {
                if !included.insert(name.clone()) {
                    continue;
                }
                let Some(text) = decode_xilinx_model(&name) else {
                    continue;
                };
                for identifier in text.split(|character: char| {
                    !(character == '_' || character.is_ascii_alphanumeric())
                }) {
                    if xilinx_names.contains(identifier) && !included.contains(identifier) {
                        pending.push(identifier.to_owned());
                    }
                }
                result.push((format!("{name}.v"), text));
            }
        }

        if want_ice40 && modules.iter().any(|name| name.starts_with("SB_")) {
            result.push(("cells_sim.v".to_owned(), ICE40_MODELS.to_owned()));
        }
        result.sort_by(|left, right| left.0.cmp(&right.0));
        result
    }
}

pub fn list_templates() -> Result<Vec<Template>, TemplateError> {
    static CACHED: std::sync::OnceLock<Vec<Template>> = std::sync::OnceLock::new();
    if let Some(templates) = CACHED.get() {
        return Ok(templates.clone());
    }
    let mut files = Vec::new();
    collect_project_files(&PROJECTS, "", &mut files);
    let mut templates = files
        .into_iter()
        .filter(|(path, _)| {
            Path::new(path)
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("alp"))
        })
        .map(|(id, bytes)| parse_template(&id, bytes))
        .collect::<Result<Vec<_>, _>>()?;
    templates.sort_by(|left, right| {
        left.priority
            .cmp(&right.priority)
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.id.cmp(&right.id))
    });
    let _ = CACHED.set(templates.clone());
    Ok(templates)
}

pub fn validate_project_name(name: &str) -> Result<(), TemplateError> {
    let trimmed = name.trim();
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if trimmed.is_empty()
        || trimmed != name
        || name == "."
        || name == ".."
        || name.chars().any(|character| {
            character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*'
                )
        })
        || name.ends_with('.')
        || name.ends_with(' ')
        || reserved.iter().any(|reserved| {
            name.split('.')
                .next()
                .is_some_and(|part| part.eq_ignore_ascii_case(reserved))
        })
    {
        return Err(TemplateError::InvalidName(name.to_owned()));
    }
    Ok(())
}

pub fn create_project(
    template_id: &str,
    name: &str,
    board: Board,
    destination: impl AsRef<Path>,
) -> Result<PathBuf, TemplateError> {
    validate_project_name(name)?;
    let template = list_templates()?
        .into_iter()
        .find(|template| template.id == template_id)
        .ok_or_else(|| TemplateError::UnknownTemplate(template_id.to_owned()))?;
    if !template.compatible_boards.contains(&board) {
        return Err(TemplateError::IncompatibleBoard {
            template: template.name,
            board,
        });
    }

    let destination = destination.as_ref();
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Project parent directory {} does not exist.",
                parent.display()
            ),
        )
        .into());
    }
    if fs::symlink_metadata(destination).is_ok() {
        return Err(TemplateError::DestinationExists(destination.to_owned()));
    }

    let stage = create_staging_directory(parent, name)?;
    let result = materialize_template(&template, name, board, &stage);
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }
    if fs::symlink_metadata(destination).is_ok() {
        let _ = fs::remove_dir_all(&stage);
        return Err(TemplateError::DestinationExists(destination.to_owned()));
    }
    if let Err(error) = fs::rename(&stage, destination) {
        let _ = fs::remove_dir_all(&stage);
        return Err(error.into());
    }
    Ok(destination.join(format!("{name}.alp")))
}

fn parse_template(id: &str, bytes: &[u8]) -> Result<Template, TemplateError> {
    let invalid = |message: String| TemplateError::InvalidTemplate {
        id: id.to_owned(),
        message,
    };
    let text = std::str::from_utf8(bytes).map_err(|error| invalid(error.to_string()))?;
    let json: serde_json::Value =
        serde_json::from_str(text).map_err(|error| invalid(error.to_string()))?;
    let metadata = json
        .get("template")
        .ok_or_else(|| invalid("missing template metadata".to_owned()))?;
    let name = metadata
        .get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| invalid("missing template name".to_owned()))?
        .to_owned();
    let description = metadata
        .get("description")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let board_scopes = metadata
        .get("boards")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| invalid("missing compatible boards".to_owned()))?;
    let mut compatible_boards = Vec::new();
    for scope in board_scopes {
        let scope = scope
            .as_str()
            .ok_or_else(|| invalid("board compatibility entries must be strings".to_owned()))?;
        let boards = template_boards(scope)
            .ok_or_else(|| invalid(format!("unknown board compatibility value {scope:?}")))?;
        for board in boards {
            if !compatible_boards.contains(&board) {
                compatible_boards.push(board);
            }
        }
    }
    if compatible_boards.is_empty() {
        return Err(invalid("template has no compatible boards".to_owned()));
    }
    let language = match metadata.get("language").and_then(serde_json::Value::as_str) {
        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "lucid" => TemplateLanguage::Lucid,
            "systemverilog" | "sv" | "verilog" => TemplateLanguage::SystemVerilog,
            other => {
                return Err(invalid(format!("unknown template language {other:?}")));
            }
        },
        None => {
            if id
                .split('/')
                .next()
                .is_some_and(|dir| dir.eq_ignore_ascii_case("SystemVerilog"))
            {
                TemplateLanguage::SystemVerilog
            } else {
                TemplateLanguage::Lucid
            }
        }
    };
    Ok(Template {
        id: id.to_owned(),
        name,
        description,
        language,
        compatible_boards,
        priority: metadata
            .get("priority")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or_default(),
        requires_mig: metadata
            .get("requiresMig")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
    })
}

fn template_boards(scope: &str) -> Option<Vec<Board>> {
    let boards = match scope.to_ascii_lowercase().as_str() {
        "all" => BOARDS.to_vec(),
        "v1" => vec![Board::Au, Board::AuPlus, Board::Cu],
        "v2" => vec![
            Board::AuV2T35,
            Board::AuV2T50,
            Board::CuV2,
            Board::PtV2T100,
            Board::PtV2T200,
        ],
        "xilinx" => BOARDS
            .into_iter()
            .filter(|board| board.family() == FpgaFamily::Artix7)
            .collect(),
        "auv2" => vec![Board::AuV2T35, Board::AuV2T50],
        "ptv2" => vec![Board::PtV2T100, Board::PtV2T200],
        _ => vec![Board::from_name(scope)?],
    };
    Some(boards)
}

pub fn resolve_board_names(names: &[String]) -> Vec<Board> {
    let mut boards = Vec::new();
    for name in names {
        let Some(scope) = template_boards(name) else {
            continue;
        };
        for board in scope {
            if !boards.contains(&board) {
                boards.push(board);
            }
        }
    }
    boards
}

pub fn mig_project(board: Board) -> Option<&'static str> {
    match board {
        Board::Au => Some(include_str!("../library/cores/mig.prj")),
        Board::AuPlus => Some(include_str!("../library/cores/mig_plus.prj")),
        Board::AuV2T35 => Some(include_str!("../library/cores/mig_au_v2_35t.prj")),
        Board::AuV2T50 => Some(include_str!("../library/cores/mig_au_v2_50t.prj")),
        Board::PtV2T100 => Some(include_str!("../library/cores/mig_pt_v2_100t.prj")),
        Board::PtV2T200 => Some(include_str!("../library/cores/mig_pt_v2_200t.prj")),
        Board::Cu | Board::CuV2 => None,
    }
}

fn materialize_template(
    template: &Template,
    name: &str,
    board: Board,
    destination: &Path,
) -> Result<(), TemplateError> {
    let template_path = Path::new(&template.id);
    let template_directory = template_path.parent().unwrap_or_else(|| Path::new(""));
    let mut files = Vec::new();
    collect_project_files(&PROJECTS, "", &mut files);
    for (path, bytes) in files {
        let relative = Path::new(&path);
        if relative == template_path
            || relative
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("alp"))
        {
            continue;
        }
        let Some(relative) = relative.strip_prefix(template_directory).ok() else {
            continue;
        };
        if is_generated_project_asset(relative) {
            continue;
        }
        let output = destination.join(relative);
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(output, bytes)?;
    }

    let source = PROJECTS
        .get_file(&template.id)
        .ok_or_else(|| TemplateError::UnknownTemplate(template.id.clone()))?
        .contents();
    let mut root: serde_json::Value =
        serde_json::from_slice(source).map_err(|error| TemplateError::InvalidTemplate {
            id: template.id.clone(),
            message: error.to_string(),
        })?;
    let root_object = root
        .as_object_mut()
        .ok_or_else(|| TemplateError::InvalidTemplate {
            id: template.id.clone(),
            message: "project root must be a JSON object".to_owned(),
        })?;
    root_object.remove("template");
    let project = root_object
        .get_mut("project")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| TemplateError::InvalidTemplate {
            id: template.id.clone(),
            message: "missing project object".to_owned(),
        })?;
    project.insert(
        "type".to_owned(),
        serde_json::Value::String("V1.4".to_owned()),
    );
    project.insert(
        "projectName".to_owned(),
        serde_json::Value::String(name.to_owned()),
    );
    project.insert(
        "board".to_owned(),
        serde_json::Value::String(board.name().to_owned()),
    );
    let path = destination.join(format!("{name}.alp"));
    fs::write(
        path,
        serde_json::to_vec_pretty(&root).map_err(|error| TemplateError::InvalidTemplate {
            id: template.id.clone(),
            message: error.to_string(),
        })?,
    )?;
    Ok(())
}

fn collect_project_files(
    directory: &Dir<'static>,
    prefix: &str,
    output: &mut Vec<(String, &'static [u8])>,
) {
    for entry in directory.entries() {
        match entry {
            DirEntry::Dir(child) => {
                let path = join_relative(
                    prefix,
                    child
                        .path()
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .as_ref(),
                );
                collect_project_files(child, &path, output);
            }
            DirEntry::File(file) => {
                let path = join_relative(
                    prefix,
                    file.path()
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .as_ref(),
                );
                if !is_generated_project_asset(Path::new(&path)) {
                    output.push((path, file.contents()));
                }
            }
        }
    }
}

fn is_generated_project_asset(path: &Path) -> bool {
    path.components().any(|component| {
        let component = component.as_os_str().to_string_lossy();
        matches!(
            component.as_ref(),
            ".git" | "target" | "build" | "out" | ".cache" | "__pycache__"
        )
    }) || path
        .extension()
        .is_some_and(|extension| matches!(extension.to_string_lossy().as_ref(), "pyc" | "pyo"))
}

fn create_staging_directory(parent: &Path, name: &str) -> io::Result<PathBuf> {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    for _ in 0..100 {
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = parent.join(format!(".{name}.stage-{}-{id}", std::process::id()));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to reserve a project staging directory",
    ))
}

#[cfg(feature = "sim-models")]
fn decode_xilinx_model(module: &str) -> Option<String> {
    let (_, compressed) = XILINX_MODELS.iter().find(|(name, _)| *name == module)?;
    let mut text = String::new();
    GzDecoder::new(*compressed).read_to_string(&mut text).ok()?;
    Some(text)
}

fn primitive_component(path: &str) -> Option<Component> {
    let text = match path {
        "primitives/xilinx_7series/stubs.v" => XILINX_STUBS,
        "primitives/ice40/stubs.v" => ICE40_STUBS,
        _ => return None,
    };
    component_from_bytes(path, text.as_bytes(), ComponentOrigin::Builtin)
}

fn builtin_files() -> &'static [(String, &'static [u8])] {
    static FILES: std::sync::LazyLock<Vec<(String, &'static [u8])>> =
        std::sync::LazyLock::new(|| {
            let mut files = Vec::new();
            collect_embedded(&COMPONENTS, "", &mut files);
            files.sort_by(|left, right| left.0.cmp(&right.0));
            files
        });
    &FILES
}

fn collect_embedded(
    directory: &Dir<'static>,
    prefix: &str,
    output: &mut Vec<(String, &'static [u8])>,
) {
    for entry in directory.entries() {
        match entry {
            DirEntry::Dir(child) => {
                let path = join_relative(
                    prefix,
                    child
                        .path()
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .as_ref(),
                );
                collect_embedded(child, &path, output);
            }
            DirEntry::File(file) if is_component_file(file.path()) => {
                let path = join_relative(
                    prefix,
                    file.path()
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .as_ref(),
                );
                output.push((path, file.contents()));
            }
            DirEntry::File(_) => {}
        }
    }
}

pub fn resolve_user_components_directory(directory: &Path) -> PathBuf {
    effective_component_directory(directory)
}

fn effective_component_directory(directory: &Path) -> PathBuf {
    let nested = directory.join("components");
    if nested.is_dir() {
        nested
    } else {
        directory.to_path_buf()
    }
}

fn collect_directory(root: &Path, directory: &Path, output: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with('.'))
        {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            collect_directory(root, &path, output);
        } else if file_type.is_file()
            && is_component_file(&path)
            && let Ok(relative) = path.strip_prefix(root)
        {
            output.push((relative.to_string_lossy().replace('\\', "/"), path));
        }
    }
}

fn is_component_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    matches!(
        ext.as_deref(),
        Some("luc" | "v" | "sv" | "svh" | "vh" | "acf" | "xdc" | "pcf" | "sdc")
    )
}

fn component_from_bytes(path: &str, bytes: &[u8], origin: ComponentOrigin) -> Option<Component> {
    let raw_text = std::str::from_utf8(bytes).ok()?;
    let (metadata, text) = match split_component_header(raw_text) {
        Some((header, stripped)) => (parse_metadata_header(header), stripped.to_owned()),
        None => (Metadata::default(), raw_text.to_owned()),
    };
    let file_name = Path::new(path)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(path);
    let path = match &origin {
        ComponentOrigin::Builtin => format!("alchitry-component:/{}", path.trim_start_matches('/')),
        ComponentOrigin::Directory(_) => path.to_owned(),
    };
    Some(Component {
        path,
        name: metadata.name.unwrap_or_else(|| humanize(file_name)),
        description: metadata.description.unwrap_or_default(),
        supported_boards: metadata.supported_boards,
        internal: metadata.internal,
        text,
        origin,
    })
}

fn split_component_header(text: &str) -> Option<(&str, &str)> {
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    let after_open = trimmed.strip_prefix("/**")?;
    if after_open.starts_with('*') {
        return None;
    }
    let (header, rest) = after_open.split_once("**/")?;
    if header.contains("*/") {
        return None;
    }
    let rest = rest.trim_start_matches([' ', '\t']);
    let rest = rest
        .strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
        .unwrap_or(rest);
    let rest = rest.trim_start_matches(['\r', '\n']);
    Some((header, rest))
}

fn parse_metadata_header(header: &str) -> Metadata {
    let json = format!("{{{}}}", header.trim());
    if let Ok(metadata) = serde_json::from_str(&json) {
        return metadata;
    }

    let mut fields = serde_json::Map::new();
    let mut offset = 0;
    loop {
        offset = skip_metadata_whitespace(header, offset);
        while header.as_bytes().get(offset) == Some(&b',') {
            offset += 1;
            offset = skip_metadata_whitespace(header, offset);
        }
        if offset == header.len() {
            break;
        }

        let mut key_stream =
            serde_json::Deserializer::from_str(&header[offset..]).into_iter::<String>();
        let Some(Ok(key)) = key_stream.next() else {
            break;
        };
        offset += key_stream.byte_offset();
        offset = skip_metadata_whitespace(header, offset);
        if header.as_bytes().get(offset) != Some(&b':') {
            break;
        }
        offset += 1;
        offset = skip_metadata_whitespace(header, offset);

        let mut value_stream =
            serde_json::Deserializer::from_str(&header[offset..]).into_iter::<serde_json::Value>();
        let Some(Ok(value)) = value_stream.next() else {
            break;
        };
        offset += value_stream.byte_offset();
        fields.insert(key, value);
    }

    serde_json::from_value(serde_json::Value::Object(fields)).unwrap_or_default()
}

fn skip_metadata_whitespace(header: &str, mut offset: usize) -> usize {
    while header
        .as_bytes()
        .get(offset)
        .is_some_and(u8::is_ascii_whitespace)
    {
        offset += 1;
    }
    offset
}

fn normalize_requested_path_raw(path: &str) -> Option<String> {
    let path = path
        .strip_prefix("alchitry-component:")
        .unwrap_or(path)
        .replace('\\', "/");
    let path = path.trim_start_matches('/');
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            _ => parts.push(part.to_owned()),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn normalize_requested_path(path: &str) -> Option<String> {
    let raw = normalize_requested_path_raw(path)?;
    let mut parts = raw.split('/').map(str::to_owned).collect::<Vec<_>>();
    if let Some(file_name) = parts.last_mut() {
        *file_name = snake_case_file_name(file_name);
    }
    Some(parts.join("/"))
}

fn matches_component_path(path: &str, requested: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let normalized_snake = match normalized.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/{}", snake_case_file_name(file)),
        None => snake_case_file_name(&normalized),
    };
    if normalized == requested
        || normalized.strip_prefix("library/components/") == Some(requested)
        || normalized_snake == requested
        || normalized_snake.strip_prefix("library/components/") == Some(requested)
    {
        return true;
    }
    if requested.contains('/') {
        return false;
    }
    let file_name = Path::new(&normalized)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let file_name_snake = snake_case_file_name(file_name);
    let matches_file = |candidate: &str| {
        if let Some(extension) = Path::new(requested)
            .extension()
            .and_then(|extension| extension.to_str())
        {
            candidate == requested
                || Path::new(candidate)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    == Path::new(requested)
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                    && Path::new(candidate)
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
        } else {
            Path::new(candidate)
                .file_stem()
                .and_then(|stem| stem.to_str())
                == Some(requested)
        }
    };
    matches_file(file_name) || matches_file(&file_name_snake)
}

fn snake_case_file_name(name: &str) -> String {
    let path = Path::new(name);
    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
        return name.to_owned();
    };
    let extension = path.extension().and_then(|extension| extension.to_str());
    let mut result = String::new();
    let chars = stem.chars().collect::<Vec<_>>();
    for (index, ch) in chars.iter().copied().enumerate() {
        if ch.is_ascii_uppercase() {
            let previous_is_lower = index > 0
                && (chars[index - 1].is_ascii_lowercase() || chars[index - 1].is_ascii_digit());
            let acronym_end = index > 0
                && chars[index - 1].is_ascii_uppercase()
                && chars
                    .get(index + 1)
                    .is_some_and(|next| next.is_ascii_lowercase());
            if (previous_is_lower || acronym_end) && !result.ends_with('_') {
                result.push('_');
            }
            result.push(ch.to_ascii_lowercase());
        } else {
            result.push(ch);
        }
    }
    if let Some(extension) = extension {
        format!("{result}.{extension}")
    } else {
        result
    }
}

fn humanize(file_stem: &str) -> String {
    file_stem
        .split(['_', '-', ' '])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn join_relative(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        humanize, list_templates, matches_component_path, normalize_requested_path,
        parse_metadata_header, snake_case_file_name, split_component_header,
    };

    #[test]
    fn templates_are_sorted_by_non_decreasing_priority() {
        let templates = list_templates().unwrap();
        assert!(
            templates
                .windows(2)
                .all(|pair| pair[0].priority <= pair[1].priority)
        );
    }

    #[test]
    fn normalize_requested_path_strips_scheme_normalizes_separators_and_rejects_traversal() {
        assert_eq!(
            normalize_requested_path("alchitry-component:/Conditioning/resetConditioner.luc"),
            Some("Conditioning/reset_conditioner.luc".to_owned())
        );
        assert_eq!(
            normalize_requested_path(r"/Memory\./simpleDualPortRam.v"),
            Some("Memory/simple_dual_port_ram.v".to_owned())
        );
        assert_eq!(normalize_requested_path(""), None);
        assert_eq!(normalize_requested_path("/./"), None);
        assert_eq!(normalize_requested_path("Memory/../fifo.luc"), None);
        assert_eq!(normalize_requested_path("../escape.luc"), None);
    }

    #[test]
    fn snake_case_file_name_handles_acronyms_digits_and_extensionless_names() {
        assert_eq!(
            snake_case_file_name("resetConditioner.luc"),
            "reset_conditioner.luc"
        );
        assert_eq!(
            snake_case_file_name("HDMIReceiver.luc"),
            "hdmi_receiver.luc"
        );
        assert_eq!(snake_case_file_name("spi2Master.v"), "spi2_master.v");
        assert_eq!(snake_case_file_name("UARTTx"), "uart_tx");
        assert_eq!(snake_case_file_name("already_snake.sv"), "already_snake.sv");
        assert_eq!(snake_case_file_name("DDR3"), "ddr3");
    }

    #[test]
    fn matches_component_path_supports_exact_prefix_basename_and_stem_matching() {
        assert!(matches_component_path("Memory/fifo.luc", "Memory/fifo.luc"));
        assert!(matches_component_path(
            "library/components/Memory/fifo.luc",
            "Memory/fifo.luc"
        ));
        assert!(matches_component_path(
            r"Memory\fifo.luc",
            "Memory/fifo.luc"
        ));
        assert!(matches_component_path("Memory/fifo.luc", "fifo.luc"));
        assert!(matches_component_path("Memory/fifo.luc", "fifo"));
        assert!(!matches_component_path("Memory/fifo.luc", "fifo.v"));
        assert!(!matches_component_path("Memory/fifo.luc", "Other/fifo.luc"));
    }

    #[test]
    fn split_component_header_handles_bom_crlf_and_rejects_non_metadata_comments() {
        let with_bom_crlf = "\u{feff}/**\r\n\"name\": \"Demo\"\r\n**/  \r\n\r\nmodule demo {}\r\n";
        let (header, body) = split_component_header(with_bom_crlf).unwrap();
        assert_eq!(header.trim(), "\"name\": \"Demo\"");
        assert_eq!(body, "module demo {}\r\n");

        // Triple-star doc comments are not metadata headers.
        assert_eq!(
            split_component_header("/*** banner ***/\nmodule a {}"),
            None
        );
        // Embedded `*/` terminates a regular comment, so it is rejected as a metadata header.
        assert_eq!(
            split_component_header("/** \"name\": \"x\" */ stray **/\nmodule a {}"),
            None
        );
        // Unterminated header returns None.
        assert_eq!(split_component_header("/** \"name\": \"x\""), None);
    }

    #[test]
    fn parse_metadata_header_handles_valid_loose_and_malformed_json() {
        let strict = parse_metadata_header(
            r#""name": "Strict", "description": "Desc", "supportedBoards": ["Au"]"#,
        );
        assert_eq!(strict.name.as_deref(), Some("Strict"));
        assert_eq!(strict.description.as_deref(), Some("Desc"));
        assert_eq!(strict.supported_boards, vec!["Au"]);

        // Loose JSON: trailing comma and missing comma between fields.
        let loose = parse_metadata_header(
            "\"name\": \"Loose\"\n\"description\": \"No comma\", \"supportedBoards\": [\"Cu\"],",
        );
        assert_eq!(loose.name.as_deref(), Some("Loose"));
        assert_eq!(loose.description.as_deref(), Some("No comma"));
        assert_eq!(loose.supported_boards, vec!["Cu"]);

        // Malformed header falls back to defaults without panicking.
        let malformed = parse_metadata_header("not valid json at all");
        assert_eq!(malformed.name, None);
        assert_eq!(malformed.description, None);
        assert!(malformed.supported_boards.is_empty());
    }

    #[test]
    fn humanize_formats_underscores_hyphens_and_spaces() {
        assert_eq!(humanize("reset_conditioner"), "Reset Conditioner");
        assert_eq!(humanize("my-custom  module"), "My Custom Module");
        assert_eq!(humanize("___"), "");
    }
}
