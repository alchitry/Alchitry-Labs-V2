use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_constraints::default_board_bitstream_xdc;
use serde_json::{Map, Value};

use crate::version::{
    ProjectVersion, camel_to_snake_case, check_project_version, upgrade_camel_case_identifiers,
};

pub const SOURCE_DIR: &str = "source";
pub const CONSTRAINT_DIR: &str = "constraint";
pub const TEST_DIR: &str = "tests";
pub const CORES_DIR: &str = "cores";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewFileKind {
    Lucid,
    SystemVerilog,
    SystemVerilogHeader,
    Acf,
    Xdc,
    Pcf,
    Sdc,
    PythonTest,
    SystemVerilogTest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportFileCategory {
    Source,
    Constraint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportFileKind {
    Lucid,
    SystemVerilog,
    SystemVerilogHeader,
    Acf,
    Xdc,
    Pcf,
    Sdc,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImportConflictPolicy {
    #[default]
    Error,
    Overwrite,
    Rename,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportFileOptions {
    pub category_filter: Option<ImportFileCategory>,
    pub conflict_policy: ImportConflictPolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportedFileDisposition {
    Copied,
    Overwritten,
    RenamedCopy,
    RegisteredInPlace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedProjectFile {
    pub source: PathBuf,
    pub path: PathBuf,
    pub relative_path: PathBuf,
    pub kind: ImportFileKind,
    pub disposition: ImportedFileDisposition,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportPlanEntry {
    ReadyToCopy {
        source: PathBuf,
        destination: PathBuf,
        relative_path: PathBuf,
        kind: ImportFileKind,
    },
    ReadyToRegisterInPlace {
        source: PathBuf,
        relative_path: PathBuf,
        kind: ImportFileKind,
    },
    Conflict {
        source: PathBuf,
        destination: PathBuf,
        relative_path: PathBuf,
        kind: ImportFileKind,
        already_registered: bool,
    },
    AlreadyRegistered {
        source: PathBuf,
        relative_path: PathBuf,
        kind: ImportFileKind,
    },
    Invalid {
        source: PathBuf,
        reason: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportPlan {
    pub entries: Vec<ImportPlanEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IpCoreScan {
    pub found: Vec<String>,
    pub missing_stub: Vec<String>,
    pub missing_xci: Vec<String>,
}

impl ImportFileKind {
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "luc" => Some(Self::Lucid),
            "sv" | "v" => Some(Self::SystemVerilog),
            "svh" | "vh" => Some(Self::SystemVerilogHeader),
            "acf" => Some(Self::Acf),
            "xdc" => Some(Self::Xdc),
            "pcf" => Some(Self::Pcf),
            "sdc" => Some(Self::Sdc),
            _ => None,
        }
    }

    pub const fn category(self) -> ImportFileCategory {
        match self {
            Self::Lucid | Self::SystemVerilog | Self::SystemVerilogHeader => {
                ImportFileCategory::Source
            }
            Self::Acf | Self::Xdc | Self::Pcf | Self::Sdc => ImportFileCategory::Constraint,
        }
    }

    pub const fn default_folder(self) -> &'static str {
        match self.category() {
            ImportFileCategory::Source => SOURCE_DIR,
            ImportFileCategory::Constraint => CONSTRAINT_DIR,
        }
    }

    fn list_key(self) -> &'static str {
        match self.category() {
            ImportFileCategory::Source => "sourceFiles",
            ImportFileCategory::Constraint => "constraintFiles",
        }
    }

    pub fn check_board_compatibility(self, board: Option<Board>) -> Result<(), &'static str> {
        let Some(board) = board else {
            return Ok(());
        };
        match (self, board.family()) {
            (Self::Xdc, FpgaFamily::Ice40) => {
                Err("XDC constraint files are only supported on Xilinx boards.")
            }
            (Self::Pcf, FpgaFamily::Artix7) => {
                Err("PCF constraint files are only supported on Lattice boards.")
            }
            (Self::Sdc, FpgaFamily::Artix7) => {
                Err("SDC constraint files are only supported on Lattice boards.")
            }
            _ => Ok(()),
        }
    }
}

impl NewFileKind {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Lucid => "luc",
            Self::SystemVerilog => "sv",
            Self::SystemVerilogHeader => "svh",
            Self::Acf => "acf",
            Self::Xdc => "xdc",
            Self::Pcf => "pcf",
            Self::Sdc => "sdc",
            Self::PythonTest => "py",
            Self::SystemVerilogTest => "sv",
        }
    }

    pub const fn default_folder(self) -> &'static str {
        match self {
            Self::Lucid | Self::SystemVerilog | Self::SystemVerilogHeader => SOURCE_DIR,
            Self::Acf | Self::Xdc | Self::Pcf | Self::Sdc => CONSTRAINT_DIR,
            Self::PythonTest | Self::SystemVerilogTest => TEST_DIR,
        }
    }

    fn list_key(self) -> &'static str {
        match self {
            Self::Lucid | Self::SystemVerilog | Self::SystemVerilogHeader => "sourceFiles",
            Self::Acf | Self::Xdc | Self::Pcf | Self::Sdc => "constraintFiles",
            Self::PythonTest | Self::SystemVerilogTest => "testFiles",
        }
    }
}

pub fn create_project_file(
    project_path: impl AsRef<Path>,
    relative_path: impl AsRef<Path>,
    kind: NewFileKind,
    contents: &str,
) -> io::Result<PathBuf> {
    let relative_path = validate_relative_file_path(relative_path.as_ref(), kind)?;
    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?;
    let target = project_root.join(&relative_path);
    ensure_no_symlink_parents(project_root, &relative_path)?;

    let mut json = read_project_json(&project_path)?;
    {
        let project = project_data_mut(&mut json)?;
        ensure_no_registered_collision(project, &relative_path)?;
    }
    if fs::symlink_metadata(&target).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("Project file {} already exists.", target.display()),
        ));
    }

    let mut created_directories = Vec::new();
    create_parent_directories(project_root, &relative_path, &mut created_directories)?;
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
    {
        Ok(file) => file,
        Err(error) => {
            remove_empty_directories(&created_directories);
            return Err(error);
        }
    };
    if let Err(error) = file
        .write_all(contents.as_bytes())
        .and_then(|_| file.sync_all())
    {
        let _ = fs::remove_file(&target);
        remove_empty_directories(&created_directories);
        return Err(error);
    }
    drop(file);

    let registration = project_data_mut(&mut json)
        .and_then(|project| register_reference(project, kind, &relative_path));
    if let Err(error) = registration.and_then(|_| write_project_json(&project_path, &mut json)) {
        let _ = fs::remove_file(&target);
        remove_empty_directories(&created_directories);
        return Err(error);
    }
    Ok(target)
}

pub fn add_project_components(
    project_path: impl AsRef<Path>,
    component_paths: &[String],
) -> io::Result<()> {
    let project_path = project_file_path(project_path.as_ref())?;
    let mut json = read_project_json(&project_path)?;
    let project = project_data_mut(&mut json)?;
    let mut registered = HashSet::new();
    for key in ["sourceFiles", "constraintFiles"] {
        if let Some(files) = project.get(key).and_then(Value::as_array) {
            for reference in files {
                let file = reference.get("file").unwrap_or(reference);
                if file.get("type").and_then(Value::as_str) == Some("Component")
                    && let Some(path) = file.get("path").and_then(Value::as_str)
                {
                    registered.insert(normalize_component_path(path)?);
                }
            }
        }
    }

    let mut additions = Vec::new();
    for path in component_paths {
        let path = normalize_component_path(path)?;
        if registered.insert(path.clone()) {
            let list_key = if matches!(
                Path::new(&path)
                    .extension()
                    .and_then(|extension| extension.to_str()),
                Some("acf" | "xdc" | "pcf" | "sdc")
            ) {
                "constraintFiles"
            } else {
                "sourceFiles"
            };
            additions.push((list_key, path));
        }
    }
    if additions.is_empty() {
        return Ok(());
    }

    for (list_key, path) in additions {
        let files = project
            .entry(list_key.to_owned())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Project field {list_key} must be an array."),
                )
            })?;
        files.push(serde_json::json!({
            "file": {
                "type": "Component",
                "path": path
            }
        }));
    }
    write_project_json(&project_path, &mut json)
}

/// Creates a local editable copy of a registered library component in the project
/// and replaces its read-only `Component` reference in the `.alp` file with the
/// new `DiskFile` reference so only one copy exists in the project.
pub fn copy_component_to_project(
    project_path: impl AsRef<Path>,
    component_path: impl AsRef<Path>,
    contents: &str,
) -> io::Result<PathBuf> {
    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = canonicalize_path(project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?)?;
    let component_path = component_path.as_ref();
    let file_name = component_file_name(component_path)?;
    let kind = component_file_kind(&file_name)?;
    let relative_path =
        validate_relative_file_path(&Path::new(kind.default_folder()).join(&file_name), kind)?;
    ensure_no_symlink_parents(&project_root, &relative_path)?;
    let target = project_root.join(&relative_path);

    let mut json = read_project_json(&project_path)?;
    {
        let project = project_data_mut(&mut json)?;
        ensure_no_registered_collision(project, &relative_path)?;
        if !replace_component_with_disk_reference(
            project,
            &project_root,
            component_path,
            kind,
            &relative_path,
        )? {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "Component {} is not registered in this project.",
                    component_path.display()
                ),
            ));
        }
    }
    if fs::symlink_metadata(&target).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("Project file {} already exists.", target.display()),
        ));
    }

    let mut created_directories = Vec::new();
    create_parent_directories(&project_root, &relative_path, &mut created_directories)?;
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
    {
        Ok(file) => file,
        Err(error) => {
            remove_empty_directories(&created_directories);
            return Err(error);
        }
    };
    if let Err(error) = file
        .write_all(contents.as_bytes())
        .and_then(|_| file.sync_all())
    {
        let _ = fs::remove_file(&target);
        remove_empty_directories(&created_directories);
        return Err(error);
    }
    drop(file);

    if let Err(error) = write_project_json(&project_path, &mut json) {
        let _ = fs::remove_file(&target);
        remove_empty_directories(&created_directories);
        return Err(error);
    }
    Ok(target)
}

pub fn set_project_board(project_path: impl AsRef<Path>, board: Board) -> io::Result<()> {
    let project_path = project_file_path(project_path.as_ref())?;
    let mut json = read_project_json(&project_path)?;
    project_data_mut(&mut json)?.insert("board".to_owned(), Value::String(board.name().to_owned()));
    write_project_json(&project_path, &mut json)
}

/// Sets the top-level source file in a `.alp` project by relative path, file name, declared
/// module name, or file stem, clearing `"top"` from all other source entries.
///
/// Returns the normalized relative path of the newly selected top source file.
pub fn set_project_top(project_path: impl AsRef<Path>, target: &str) -> io::Result<String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Top module or source path cannot be empty.",
        ));
    }
    let normalized_target = trimmed.replace('\\', "/");
    let normalized_target = normalized_target
        .strip_prefix("./")
        .unwrap_or(&normalized_target);

    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?;
    let mut json = read_project_json(&project_path)?;
    let project = project_data_mut(&mut json)?;
    let sources = project
        .get_mut("sourceFiles")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Project field sourceFiles must be an array.",
            )
        })?;

    let is_header = |path: &str| {
        Path::new(path)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("svh") || ext.eq_ignore_ascii_case("vh"))
    };

    let mut path_matches = Vec::new();
    let mut name_matches = Vec::new();
    let mut stem_matches = Vec::new();
    let mut decl_matches: Vec<(usize, String, Option<String>)> = Vec::new();

    for (index, reference) in sources.iter().enumerate() {
        let file = reference.get("file").unwrap_or(reference);
        let Some(ref_kind) = file.get("type").and_then(Value::as_str) else {
            continue;
        };
        let Some(raw_path) = file.get("path").and_then(Value::as_str) else {
            continue;
        };
        let norm_path = raw_path.replace('\\', "/");
        if norm_path == normalized_target
            || (!normalized_target.contains('/')
                && norm_path == format!("{SOURCE_DIR}/{normalized_target}"))
        {
            path_matches.push((index, norm_path, None));
            continue;
        }
        let parsed = Path::new(&norm_path);
        if parsed
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == normalized_target)
        {
            name_matches.push((index, norm_path.clone(), None));
        }
        if !is_header(&norm_path)
            && parsed
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem == normalized_target)
        {
            stem_matches.push((index, norm_path.clone(), None));
        }
        if ref_kind == "DiskFile" && !is_header(&norm_path) {
            let disk_path = project_root.join(&norm_path);
            if let Ok(text) = fs::read_to_string(&disk_path) {
                let ext = parsed
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(str::to_ascii_lowercase);
                let declared_names: Vec<String> = match ext.as_deref() {
                    Some("luc") => lucid_syntax::parse(&text)
                        .tree()
                        .items()
                        .filter_map(|item| match item {
                            lucid_syntax::ast::Item::Module(m) => {
                                m.name().map(|n| n.text().to_owned())
                            }
                            lucid_syntax::ast::Item::HlsModule(m) => {
                                m.name().map(|n| n.text().to_owned())
                            }
                            lucid_syntax::ast::Item::Global(_) => None,
                        })
                        .collect(),
                    Some("sv" | "v") => sv_adapter::extract_module_names(&disk_path, &text),
                    _ => Vec::new(),
                };
                if declared_names.iter().any(|name| name == normalized_target) {
                    let explicit_module = if declared_names.len() > 1
                        && declared_names.first().map(String::as_str) != Some(normalized_target)
                    {
                        Some(normalized_target.to_owned())
                    } else {
                        None
                    };
                    decl_matches.push((index, norm_path, explicit_module));
                }
            }
        }
    }

    let chosen = [path_matches, name_matches, decl_matches, stem_matches]
        .into_iter()
        .find(|matches| !matches.is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("Source file or module '{trimmed}' was not found in project sourceFiles."),
            )
        })?;
    if chosen.len() > 1 {
        let paths: Vec<&str> = chosen.iter().map(|(_, p, _)| p.as_str()).collect();
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Top target '{trimmed}' is ambiguous; matches {}. Specify a full project-relative path.",
                paths.join(", ")
            ),
        ));
    }
    let (target_index, target_path, explicit_module) = chosen.into_iter().next().unwrap();
    if is_header(&target_path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Header file '{target_path}' cannot be set as the top module."),
        ));
    }

    for (index, reference) in sources.iter_mut().enumerate() {
        if let Some(object) = reference.as_object_mut() {
            if index == target_index {
                object.insert("top".to_owned(), Value::Bool(true));
            } else {
                object.remove("top");
            }
        }
    }

    if let Some(module_name) = explicit_module {
        project.insert("top".to_owned(), Value::String(module_name));
    } else {
        project.remove("top");
    }

    write_project_json(&project_path, &mut json)?;
    Ok(target_path)
}

/// Persists project-level Vivado bitstream XDC overrides in the `.alp` file.
///
/// `"bitstreamXdc"` is only written when the normalized XDC text differs from
/// [`default_board_bitstream_xdc`]; when it matches the board default, `"bitstreamXdc"`
/// is removed from the project JSON.
pub fn set_project_bitstream_xdc(
    project_path: impl AsRef<Path>,
    board: Board,
    xdc: &str,
) -> io::Result<()> {
    let project_path = project_file_path(project_path.as_ref())?;
    let mut json = read_project_json(&project_path)?;
    let project = project_data_mut(&mut json)?;
    let normalized = xdc.replace("\r\n", "\n");
    let default_xdc = default_board_bitstream_xdc(board);
    let matches_default = normalized.trim_end_matches('\n') == default_xdc.trim_end_matches('\n');

    if matches_default {
        project.remove("bitstreamXdc");
    } else {
        project.insert("bitstreamXdc".to_owned(), Value::String(normalized));
    }
    write_project_json(&project_path, &mut json)
}

pub fn sync_project_ip_cores(project_path: impl AsRef<Path>) -> io::Result<IpCoreScan> {
    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?;
    let cores_dir = project_root.join(CORES_DIR);
    let mut json = read_project_json(&project_path)?;
    let mut scan = IpCoreScan::default();
    let mut cores = Vec::new();

    let core_entries = match fs::read_dir(&cores_dir) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if let Some(core_entries) = core_entries {
        let mut core_directories = Vec::new();
        for entry in core_entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.')
                || matches!(name.as_str(), "managed_ip_project" | "ip_user_files")
                || !entry.file_type()?.is_dir()
            {
                continue;
            }
            core_directories.push((name, entry.path()));
        }
        core_directories.sort_by(|left, right| left.0.cmp(&right.0));

        for (name, directory) in core_directories {
            let mut files = Vec::new();
            collect_core_files(&directory, &mut files)?;
            files.sort();
            let expected_xci = format!("{name}.xci");
            let xci = files
                .iter()
                .find(|path| path.file_name().and_then(|file| file.to_str()) == Some(&expected_xci))
                .or_else(|| {
                    files.iter().find(|path| {
                        path.extension()
                            .and_then(|extension| extension.to_str())
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("xci"))
                    })
                });
            let Some(xci) = xci else {
                scan.missing_xci.push(name);
                continue;
            };
            let expected_stub_sv = format!("{name}_stub.sv");
            let expected_stub_v = format!("{name}_stub.v");
            let stub = files
                .iter()
                .find(|path| {
                    path.file_name()
                        .and_then(|file| file.to_str())
                        .is_some_and(|file| file == expected_stub_sv || file == expected_stub_v)
                })
                .or_else(|| {
                    files.iter().find(|path| {
                        path.file_name()
                            .and_then(|file| file.to_str())
                            .is_some_and(|file| {
                                file.ends_with("_stub.sv") || file.ends_with("_stub.v")
                            })
                    })
                });
            let relative_path = |path: &Path| -> io::Result<String> {
                let relative = path.strip_prefix(project_root).map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "IP core file is outside the project directory.",
                    )
                })?;
                Ok(relative.to_string_lossy().replace('\\', "/"))
            };
            let xci_path = relative_path(xci)?;
            let mut core = serde_json::Map::new();
            core.insert("name".to_owned(), Value::String(name.clone()));
            match stub {
                Some(stub) => {
                    core.insert(
                        "stub".to_owned(),
                        serde_json::json!({
                            "type": "DiskFile",
                            "path": relative_path(stub)?
                        }),
                    );
                }
                None => {
                    scan.missing_stub.push(name.clone());
                }
            }
            core.insert(
                "files".to_owned(),
                serde_json::json!([{"type": "DiskFile", "path": xci_path}]),
            );
            scan.found.push(name);
            cores.push(Value::Object(core));
        }
    }

    project_data_mut(&mut json)?.insert("ipCores".to_owned(), Value::Array(cores));
    write_project_json(&project_path, &mut json)?;
    Ok(scan)
}

fn collect_core_files(directory: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut entries = fs::read_dir(directory)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            let dir_name = entry.file_name();
            let dir_name = dir_name.to_str().unwrap_or_default();
            if dir_name.eq_ignore_ascii_case("example_design")
                || dir_name.eq_ignore_ascii_case("synth")
            {
                continue;
            }
            collect_core_files(&path, files)?;
        } else if file_type.is_file() {
            files.push(path);
        }
    }
    Ok(())
}

fn normalize_component_path(path: &str) -> io::Result<String> {
    let path = path
        .strip_prefix("alchitry-component:/")
        .unwrap_or(path)
        .replace('\\', "/");
    let parsed = Path::new(&path);
    if path.is_empty()
        || parsed.is_absolute()
        || parsed
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        || !matches!(
            parsed
                .extension()
                .and_then(|extension| extension.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("luc" | "v" | "sv" | "svh" | "vh" | "acf" | "xdc" | "pcf" | "sdc")
        )
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Component path must be a safe relative library file path.",
        ));
    }
    Ok(path)
}

pub fn rename_project_file(
    project_path: impl AsRef<Path>,
    target_path: impl AsRef<Path>,
    new_name: &str,
) -> io::Result<PathBuf> {
    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = canonicalize_path(project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?)?;
    let target_path = target_path.as_ref();
    let old_relative = project_relative_existing_path(&project_root, target_path)?;
    ensure_no_symlink_parents(&project_root, &old_relative)?;
    let old_target = project_root.join(&old_relative);
    let old_meta = fs::symlink_metadata(&old_target)?;
    if !old_meta.is_file() || old_meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Project file {} is not a regular file.",
                old_target.display()
            ),
        ));
    }

    let normalized_new_name = validate_rename_file_name(new_name, &old_relative)?;
    let new_relative = match old_relative.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(&normalized_new_name),
        _ => PathBuf::from(&normalized_new_name),
    };
    if paths_equal(
        &normalized_path(&old_relative),
        &normalized_path(&new_relative),
    ) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "New file name is the same as the current file name.",
        ));
    }
    ensure_no_symlink_parents(&project_root, &new_relative)?;
    let new_target = project_root.join(&new_relative);
    if path_exists(&new_target)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("Project file {} already exists.", new_target.display()),
        ));
    }

    let mut json = read_project_json(&project_path)?;
    let project = project_data_mut(&mut json)?;
    ensure_no_registered_collision(project, &new_relative)?;
    if !replace_registered_disk_path(project, &project_root, &old_target, &new_relative)? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Project file {} is not registered in this project.",
                old_target.display()
            ),
        ));
    }

    fs::rename(&old_target, &new_target)?;
    if let Err(error) = write_project_json(&project_path, &mut json) {
        let _ = fs::rename(&new_target, &old_target);
        return Err(error);
    }
    Ok(new_target)
}

pub fn delete_project_ip_core(project_path: impl AsRef<Path>, core_name: &str) -> io::Result<()> {
    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = canonicalize_path(project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?)?;

    let mut json = read_project_json(&project_path)?;
    let project = project_data_mut(&mut json)?;
    let Some(cores) = project.get_mut("ipCores").and_then(Value::as_array_mut) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("IP core \"{core_name}\" is not registered in this project."),
        ));
    };
    let original_len = cores.len();
    cores.retain(|core| core.get("name").and_then(Value::as_str) != Some(core_name));
    if cores.len() == original_len {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("IP core \"{core_name}\" is not registered in this project."),
        ));
    }

    write_project_json(&project_path, &mut json)?;

    if is_safe_ip_core_dir_name(core_name) {
        let relative = Path::new(CORES_DIR).join(core_name);
        if ensure_no_symlink_parents(&project_root, &relative).is_ok() {
            let core_dir = project_root.join(&relative);
            if let Ok(metadata) = fs::symlink_metadata(&core_dir)
                && metadata.is_dir()
                && !metadata.file_type().is_symlink()
            {
                fs::remove_dir_all(&core_dir)?;
            }
        }
    }
    Ok(())
}

fn is_safe_ip_core_dir_name(name: &str) -> bool {
    if name.is_empty()
        || matches!(name, "managed_ip_project" | ".Xil" | "ip_user_files")
        || name.contains(['/', '\\'])
    {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

pub fn delete_project_file(
    project_path: impl AsRef<Path>,
    target_path: impl AsRef<Path>,
) -> io::Result<()> {
    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = canonicalize_path(project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?)?;
    let target_path = target_path.as_ref();

    let mut json = read_project_json(&project_path)?;
    let project = project_data_mut(&mut json)?;
    let removed_disk_path = remove_registered_reference(project, &project_root, target_path)?;
    let Some(removed_disk_path) = removed_disk_path else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Project file {} is not registered in this project.",
                target_path.display()
            ),
        ));
    };

    write_project_json(&project_path, &mut json)?;
    if let Some(disk_path) = removed_disk_path
        && path_starts_with(&disk_path, &project_root)
        && let Ok(relative) = disk_path.strip_prefix(&project_root)
        && ensure_no_symlink_parents(&project_root, relative).is_ok()
        && let Ok(metadata) = fs::symlink_metadata(&disk_path)
        && metadata.is_file()
        && !metadata.file_type().is_symlink()
    {
        fs::remove_file(&disk_path)?;
    }
    Ok(())
}

pub fn register_project_file(
    project_path: impl AsRef<Path>,
    relative_path: impl AsRef<Path>,
    kind: NewFileKind,
) -> io::Result<()> {
    let relative_path = validate_relative_file_path(relative_path.as_ref(), kind)?;
    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?;
    let target = project_root.join(&relative_path);
    ensure_no_symlink_parents(project_root, &relative_path)?;
    if !target.is_file() || fs::symlink_metadata(&target)?.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Project file {} does not exist as a regular file.",
                target.display()
            ),
        ));
    }
    let mut json = read_project_json(&project_path)?;
    let project = project_data_mut(&mut json)?;
    ensure_no_registered_collision(project, &relative_path)?;
    register_reference(project, kind, &relative_path)?;
    write_project_json(&project_path, &mut json)
}

/// Inspects candidate source/constraint file paths against a project without
/// modifying disk or `.alp`, classifying each path as ready to copy, ready to
/// register in place, conflicting with an existing destination, already
/// registered, or invalid.
pub fn plan_project_file_imports(
    project_path: impl AsRef<Path>,
    source_paths: &[impl AsRef<Path>],
    category_filter: Option<ImportFileCategory>,
) -> io::Result<ImportPlan> {
    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = canonicalize_path(project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?)?;
    let mut json = read_project_json(&project_path)?;
    let project = project_data_mut(&mut json)?;
    let board = project
        .get("board")
        .and_then(Value::as_str)
        .and_then(Board::from_name);

    let mut seen_sources = Vec::<PathBuf>::new();
    let mut planned_destinations = Vec::<String>::new();
    let mut entries = Vec::with_capacity(source_paths.len());

    for raw_source in source_paths {
        let source = raw_source.as_ref().to_path_buf();
        let entry = classify_import_candidate(
            &project_root,
            project,
            board,
            &source,
            category_filter,
            &mut seen_sources,
            &mut planned_destinations,
        );
        if let Some(entry) = entry {
            entries.push(entry);
        }
    }

    Ok(ImportPlan { entries })
}

/// Imports a single existing source or constraint file into the project.
pub fn import_project_file(
    project_path: impl AsRef<Path>,
    source_path: impl AsRef<Path>,
    options: ImportFileOptions,
) -> io::Result<ImportedProjectFile> {
    let mut imported = import_project_files(project_path, &[source_path.as_ref()], options)?;
    imported.pop().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "No file was provided to import.",
        )
    })
}

/// Atomically imports one or more existing source/constraint files into the project.
///
/// External files are copied into `source/` or `constraint/` and registered in
/// the `.alp` file. Untracked regular files that already reside inside the
/// project directory (outside generated build directories and `cores/`) are
/// registered in place without duplicating them.
pub fn import_project_files(
    project_path: impl AsRef<Path>,
    source_paths: &[impl AsRef<Path>],
    options: ImportFileOptions,
) -> io::Result<Vec<ImportedProjectFile>> {
    if source_paths.is_empty() {
        return Ok(Vec::new());
    }
    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = canonicalize_path(project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?)?;
    let mut json = read_project_json(&project_path)?;
    let board = {
        let project = project_data_mut(&mut json)?;
        project
            .get("board")
            .and_then(Value::as_str)
            .and_then(Board::from_name)
    };

    enum PendingAction {
        Copy {
            source: PathBuf,
            destination: PathBuf,
            relative_path: PathBuf,
            kind: ImportFileKind,
            contents: String,
            renamed: bool,
        },
        Overwrite {
            source: PathBuf,
            destination: PathBuf,
            relative_path: PathBuf,
            kind: ImportFileKind,
            contents: String,
            register_in_alp: bool,
        },
        RegisterInPlace {
            source: PathBuf,
            path: PathBuf,
            relative_path: PathBuf,
            kind: ImportFileKind,
        },
    }

    let mut seen_sources = Vec::<PathBuf>::new();
    let mut claimed_destinations = Vec::<String>::new();
    let mut actions = Vec::with_capacity(source_paths.len());

    {
        let project = project_data_mut(&mut json)?;
        for raw_source in source_paths {
            let source = raw_source.as_ref().to_path_buf();
            let canonical_source = validate_import_source_file(&source)?;
            if seen_sources
                .iter()
                .any(|existing| existing == &canonical_source)
            {
                continue;
            }
            seen_sources.push(canonical_source.clone());

            let contents = read_import_utf8(&canonical_source)?;
            let kind = resolve_import_kind(&source, options.category_filter, board)?;

            if let Some(in_project_rel) =
                in_project_registration_relative(&project_root, &source, &canonical_source)?
            {
                if find_registered_list(project, &project_root, &canonical_source).is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!(
                            "File {} is already registered in this project.",
                            display_import_name(&source)
                        ),
                    ));
                }
                let normalized = normalized_path(&in_project_rel);
                if claimed_destinations
                    .iter()
                    .any(|claimed| paths_equal(claimed, &normalized))
                {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!(
                            "Multiple selected files resolve to project path {}.",
                            in_project_rel.display()
                        ),
                    ));
                }
                claimed_destinations.push(normalized);
                actions.push(PendingAction::RegisterInPlace {
                    source,
                    path: project_root.join(&in_project_rel),
                    relative_path: in_project_rel,
                    kind,
                });
                continue;
            }

            let normalized_name = normalize_imported_file_name(&source)?;
            let mut relative_path = Path::new(kind.default_folder()).join(&normalized_name);
            ensure_no_symlink_parents(&project_root, &relative_path)?;
            let mut target = project_root.join(&relative_path);

            let existing_meta = match fs::symlink_metadata(&target) {
                Ok(meta) => Some(meta),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            let registered_list =
                find_registered_list_for_relative(project, &project_root, &relative_path);
            let batch_claimed = claimed_destinations
                .iter()
                .any(|claimed| paths_equal(claimed, &normalized_path(&relative_path)));

            let has_collision =
                existing_meta.is_some() || registered_list.is_some() || batch_claimed;

            if !has_collision {
                claimed_destinations.push(normalized_path(&relative_path));
                actions.push(PendingAction::Copy {
                    source,
                    destination: target,
                    relative_path,
                    kind,
                    contents,
                    renamed: false,
                });
                continue;
            }

            match options.conflict_policy {
                ImportConflictPolicy::Error => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        if batch_claimed {
                            format!("Multiple selected files share the name '{normalized_name}'.")
                        } else {
                            format!("Project file {} already exists.", relative_path.display())
                        },
                    ));
                }
                ImportConflictPolicy::Overwrite => {
                    if batch_claimed {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            format!("Multiple selected files share the name '{normalized_name}'."),
                        ));
                    }
                    if let Some(meta) = existing_meta.as_ref()
                        && (!meta.is_file() || meta.file_type().is_symlink())
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "Project path {} exists and is not a regular file.",
                                relative_path.display()
                            ),
                        ));
                    }
                    if let Some(list) = registered_list
                        && list != kind.list_key()
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            format!(
                                "Project path {} is already registered in another section.",
                                relative_path.display()
                            ),
                        ));
                    }
                    claimed_destinations.push(normalized_path(&relative_path));
                    actions.push(PendingAction::Overwrite {
                        source,
                        destination: target,
                        relative_path,
                        kind,
                        contents,
                        register_in_alp: registered_list.is_none(),
                    });
                }
                ImportConflictPolicy::Rename => {
                    relative_path = unique_import_relative_path(
                        &project_root,
                        project,
                        kind,
                        &normalized_name,
                        &claimed_destinations,
                    )?;
                    ensure_no_symlink_parents(&project_root, &relative_path)?;
                    target = project_root.join(&relative_path);
                    claimed_destinations.push(normalized_path(&relative_path));
                    actions.push(PendingAction::Copy {
                        source,
                        destination: target,
                        relative_path,
                        kind,
                        contents,
                        renamed: true,
                    });
                }
            }
        }
    }

    let mut created_directories = Vec::<PathBuf>::new();
    let mut created_files = Vec::<PathBuf>::new();
    let mut overwritten_backups = Vec::<(PathBuf, Option<Vec<u8>>)>::new();
    let mut imported = Vec::with_capacity(actions.len());
    let mut alp_dirty = false;

    let rollback = |created_dirs: &[PathBuf],
                    created_files: &[PathBuf],
                    backups: &[(PathBuf, Option<Vec<u8>>)]| {
        for (path, original) in backups.iter().rev() {
            match original {
                Some(bytes) => {
                    let _ = fs::write(path, bytes);
                }
                None => {
                    let _ = fs::remove_file(path);
                }
            }
        }
        for path in created_files.iter().rev() {
            let _ = fs::remove_file(path);
        }
        remove_empty_directories(created_dirs);
    };

    for action in actions {
        match action {
            PendingAction::Copy {
                source,
                destination,
                relative_path,
                kind,
                contents,
                renamed,
            } => {
                if let Err(error) = create_parent_directories(
                    &project_root,
                    &relative_path,
                    &mut created_directories,
                )
                .and_then(|_| write_new_file(&destination, contents.as_bytes()))
                {
                    rollback(&created_directories, &created_files, &overwritten_backups);
                    return Err(error);
                }
                created_files.push(destination.clone());
                if let Err(error) = project_data_mut(&mut json)
                    .and_then(|project| register_import_reference(project, kind, &relative_path))
                {
                    rollback(&created_directories, &created_files, &overwritten_backups);
                    return Err(error);
                }
                alp_dirty = true;
                imported.push(ImportedProjectFile {
                    source,
                    path: destination,
                    relative_path,
                    kind,
                    disposition: if renamed {
                        ImportedFileDisposition::RenamedCopy
                    } else {
                        ImportedFileDisposition::Copied
                    },
                });
            }
            PendingAction::Overwrite {
                source,
                destination,
                relative_path,
                kind,
                contents,
                register_in_alp,
            } => {
                let backup = match fs::read(&destination) {
                    Ok(bytes) => Some(bytes),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                    Err(error) => {
                        rollback(&created_directories, &created_files, &overwritten_backups);
                        return Err(error);
                    }
                };
                if let Err(error) = create_parent_directories(
                    &project_root,
                    &relative_path,
                    &mut created_directories,
                )
                .and_then(|_| write_overwrite_file(&destination, contents.as_bytes()))
                {
                    rollback(&created_directories, &created_files, &overwritten_backups);
                    return Err(error);
                }
                overwritten_backups.push((destination.clone(), backup));
                if register_in_alp {
                    if let Err(error) = project_data_mut(&mut json).and_then(|project| {
                        register_import_reference(project, kind, &relative_path)
                    }) {
                        rollback(&created_directories, &created_files, &overwritten_backups);
                        return Err(error);
                    }
                    alp_dirty = true;
                }
                imported.push(ImportedProjectFile {
                    source,
                    path: destination,
                    relative_path,
                    kind,
                    disposition: ImportedFileDisposition::Overwritten,
                });
            }
            PendingAction::RegisterInPlace {
                source,
                path,
                relative_path,
                kind,
            } => {
                if let Err(error) = project_data_mut(&mut json)
                    .and_then(|project| register_import_reference(project, kind, &relative_path))
                {
                    rollback(&created_directories, &created_files, &overwritten_backups);
                    return Err(error);
                }
                alp_dirty = true;
                imported.push(ImportedProjectFile {
                    source,
                    path,
                    relative_path,
                    kind,
                    disposition: ImportedFileDisposition::RegisteredInPlace,
                });
            }
        }
    }

    if alp_dirty && let Err(error) = write_project_json(&project_path, &mut json) {
        rollback(&created_directories, &created_files, &overwritten_backups);
        return Err(error);
    }

    Ok(imported)
}

fn classify_import_candidate(
    project_root: &Path,
    project: &Map<String, Value>,
    board: Option<Board>,
    source: &Path,
    category_filter: Option<ImportFileCategory>,
    seen_sources: &mut Vec<PathBuf>,
    planned_destinations: &mut Vec<String>,
) -> Option<ImportPlanEntry> {
    let canonical_source = match validate_import_source_file(source) {
        Ok(path) => path,
        Err(error) => {
            return Some(ImportPlanEntry::Invalid {
                source: source.to_path_buf(),
                reason: error.to_string(),
            });
        }
    };
    if seen_sources
        .iter()
        .any(|existing| existing == &canonical_source)
    {
        return None;
    }
    seen_sources.push(canonical_source.clone());

    if let Err(error) = read_import_utf8(&canonical_source) {
        return Some(ImportPlanEntry::Invalid {
            source: source.to_path_buf(),
            reason: error.to_string(),
        });
    }

    let kind = match resolve_import_kind(source, category_filter, board) {
        Ok(kind) => kind,
        Err(error) => {
            return Some(ImportPlanEntry::Invalid {
                source: source.to_path_buf(),
                reason: error.to_string(),
            });
        }
    };

    match in_project_registration_relative(project_root, source, &canonical_source) {
        Ok(Some(in_project_rel)) => {
            if find_registered_list(project, project_root, &canonical_source).is_some() {
                return Some(ImportPlanEntry::AlreadyRegistered {
                    source: source.to_path_buf(),
                    relative_path: in_project_rel,
                    kind,
                });
            }
            let normalized = normalized_path(&in_project_rel);
            if planned_destinations
                .iter()
                .any(|claimed| paths_equal(claimed, &normalized))
            {
                return Some(ImportPlanEntry::Invalid {
                    source: source.to_path_buf(),
                    reason: format!(
                        "Multiple selected files resolve to project path {}.",
                        in_project_rel.display()
                    ),
                });
            }
            planned_destinations.push(normalized);
            return Some(ImportPlanEntry::ReadyToRegisterInPlace {
                source: source.to_path_buf(),
                relative_path: in_project_rel,
                kind,
            });
        }
        Ok(None) => {}
        Err(error) => {
            return Some(ImportPlanEntry::Invalid {
                source: source.to_path_buf(),
                reason: error.to_string(),
            });
        }
    }

    let normalized_name = match normalize_imported_file_name(source) {
        Ok(name) => name,
        Err(error) => {
            return Some(ImportPlanEntry::Invalid {
                source: source.to_path_buf(),
                reason: error.to_string(),
            });
        }
    };
    let relative_path = Path::new(kind.default_folder()).join(&normalized_name);
    if let Err(error) = ensure_no_symlink_parents(project_root, &relative_path) {
        return Some(ImportPlanEntry::Invalid {
            source: source.to_path_buf(),
            reason: error.to_string(),
        });
    }
    let normalized_dest = normalized_path(&relative_path);
    if planned_destinations
        .iter()
        .any(|claimed| paths_equal(claimed, &normalized_dest))
    {
        return Some(ImportPlanEntry::Invalid {
            source: source.to_path_buf(),
            reason: format!("Multiple selected files share the name '{normalized_name}'."),
        });
    }

    let destination = project_root.join(&relative_path);
    let exists_on_disk = match fs::symlink_metadata(&destination) {
        Ok(meta) => {
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Some(ImportPlanEntry::Invalid {
                    source: source.to_path_buf(),
                    reason: format!(
                        "Project path {} exists and is not a regular file.",
                        relative_path.display()
                    ),
                });
            }
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Some(ImportPlanEntry::Invalid {
                source: source.to_path_buf(),
                reason: error.to_string(),
            });
        }
    };
    let registered_list = find_registered_list_for_relative(project, project_root, &relative_path);
    if let Some(list) = registered_list
        && list != kind.list_key()
    {
        return Some(ImportPlanEntry::Invalid {
            source: source.to_path_buf(),
            reason: format!(
                "Project path {} is already registered in another section.",
                relative_path.display()
            ),
        });
    }

    planned_destinations.push(normalized_dest);
    let already_registered = registered_list.is_some();
    if exists_on_disk || already_registered {
        Some(ImportPlanEntry::Conflict {
            source: source.to_path_buf(),
            destination,
            relative_path,
            kind,
            already_registered,
        })
    } else {
        Some(ImportPlanEntry::ReadyToCopy {
            source: source.to_path_buf(),
            destination,
            relative_path,
            kind,
        })
    }
}

fn validate_import_source_file(source: &Path) -> io::Result<PathBuf> {
    let metadata = fs::metadata(source).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("Could not read '{}': {error}", display_import_name(source)),
        )
    })?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("'{}' is not a regular file.", display_import_name(source)),
        ));
    }
    canonicalize_path(source)
}

fn read_import_utf8(path: &Path) -> io::Result<String> {
    fs::read_to_string(path).map_err(|error| {
        if error.kind() == io::ErrorKind::InvalidData {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("'{}' is not valid UTF-8 text.", display_import_name(path)),
            )
        } else {
            io::Error::new(
                error.kind(),
                format!("Could not read '{}': {error}", display_import_name(path)),
            )
        }
    })
}

fn resolve_import_kind(
    source: &Path,
    category_filter: Option<ImportFileCategory>,
    board: Option<Board>,
) -> io::Result<ImportFileKind> {
    let Some(kind) = ImportFileKind::from_path(source) else {
        let message = match category_filter {
            Some(ImportFileCategory::Source) => format!(
                "'{}' is not a supported source file (.luc, .sv, .v, .svh, .vh).",
                display_import_name(source)
            ),
            Some(ImportFileCategory::Constraint) => format!(
                "'{}' is not a supported constraint file (.acf, .xdc, .pcf, .sdc).",
                display_import_name(source)
            ),
            None => format!(
                "'{}' is not a supported source or constraint file (.luc, .sv, .v, .svh, .vh, .acf, .xdc, .pcf, .sdc).",
                display_import_name(source)
            ),
        };
        return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
    };
    if let Some(expected) = category_filter
        && kind.category() != expected
    {
        let message = match expected {
            ImportFileCategory::Source => format!(
                "'{}' is a constraint file, not a source file.",
                display_import_name(source)
            ),
            ImportFileCategory::Constraint => format!(
                "'{}' is a source file, not a constraint file.",
                display_import_name(source)
            ),
        };
        return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
    }
    if let Err(message) = kind.check_board_compatibility(board) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
    }
    Ok(kind)
}

fn in_project_registration_relative(
    project_root: &Path,
    source: &Path,
    canonical_source: &Path,
) -> io::Result<Option<PathBuf>> {
    // Reject symlinks that themselves reside inside the project directory.
    if let Some(parent) = source.parent()
        && let Ok(canonical_parent) = canonicalize_path(parent)
        && path_starts_with(&canonical_parent, project_root)
        && fs::symlink_metadata(source).is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Symbolic link '{}' inside the project directory cannot be imported.",
                display_import_name(source)
            ),
        ));
    }

    if !path_starts_with(canonical_source, project_root) {
        return Ok(None);
    }
    let Ok(relative) = canonical_source.strip_prefix(project_root) else {
        return Ok(None);
    };
    if relative.as_os_str().is_empty()
        || is_generated_project_asset(relative)
        || is_in_cores_dir(relative)
    {
        return Ok(None);
    }
    ensure_no_symlink_parents(project_root, relative)?;
    let direct_target = project_root.join(relative);
    if fs::symlink_metadata(&direct_target)?
        .file_type()
        .is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Symbolic link '{}' inside the project directory cannot be imported.",
                display_import_name(source)
            ),
        ));
    }
    Ok(Some(relative.to_owned()))
}

fn is_in_cores_dir(relative: &Path) -> bool {
    matches!(
        relative.components().next(),
        Some(Component::Normal(first)) if first.to_string_lossy().eq_ignore_ascii_case(CORES_DIR)
    )
}

fn normalize_imported_file_name(source: &Path) -> io::Result<String> {
    let raw_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Invalid file name in {}.", source.display()),
            )
        })?;
    let trimmed = raw_name.trim();
    if trimmed.is_empty()
        || trimmed != raw_name
        || trimmed.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || trimmed.ends_with(['.', ' '])
        || trimmed.chars().any(char::is_control)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("File name '{raw_name}' contains invalid characters."),
        ));
    }
    let Some((stem, extension)) = trimmed.rsplit_once('.') else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("File '{raw_name}' is missing a file extension."),
        ));
    };
    let base_stem = stem.split('.').next().unwrap_or(stem);
    if stem.is_empty() || is_windows_reserved_stem(base_stem) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("File name '{raw_name}' is not valid."),
        ));
    }
    Ok(format!("{stem}.{}", extension.to_ascii_lowercase()))
}

fn unique_import_relative_path(
    project_root: &Path,
    project: &Map<String, Value>,
    kind: ImportFileKind,
    normalized_name: &str,
    claimed_destinations: &[String],
) -> io::Result<PathBuf> {
    let (stem, extension) = normalized_name
        .rsplit_once('.')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing file extension."))?;
    let folder = Path::new(kind.default_folder());
    for suffix in 1..=9999 {
        let candidate_name = format!("{stem}_{suffix}.{extension}");
        let candidate_rel = folder.join(&candidate_name);
        let candidate_norm = normalized_path(&candidate_rel);
        let candidate_abs = project_root.join(&candidate_rel);
        let claimed = claimed_destinations
            .iter()
            .any(|existing| paths_equal(existing, &candidate_norm));
        if !claimed
            && !path_exists(&candidate_abs)?
            && find_registered_list_for_relative(project, project_root, &candidate_rel).is_none()
        {
            return Ok(candidate_rel);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("Could not find an available filename for '{normalized_name}'."),
    ))
}

fn write_new_file(destination: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn write_overwrite_file(destination: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(destination)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn register_import_reference(
    project: &mut Map<String, Value>,
    kind: ImportFileKind,
    path: &Path,
) -> io::Result<()> {
    let list_key = kind.list_key();
    let files = project
        .entry(list_key.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Project field {list_key} must be an array."),
            )
        })?;
    files.push(serde_json::json!({
        "file": {
            "type": "DiskFile",
            "path": path.to_string_lossy().replace('\\', "/")
        }
    }));
    Ok(())
}

fn find_registered_list(
    project: &Map<String, Value>,
    project_root: &Path,
    canonical_target: &Path,
) -> Option<&'static str> {
    let normalized_target = normalized_path(canonical_target);
    let matches_ref = |reference: &Value| -> bool {
        disk_reference_path(reference).is_some_and(|registered| {
            let candidate = resolve_disk_candidate(project_root, registered);
            canonicalize_path(&candidate).is_ok_and(|canonical| canonical == canonical_target)
                || paths_equal(&normalized_path(&candidate), &normalized_target)
        })
    };
    for key in ["sourceFiles", "constraintFiles", "testFiles"] {
        if project
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|files| files.iter().any(matches_ref))
        {
            return Some(key);
        }
    }
    if let Some(cores) = project.get("ipCores").and_then(Value::as_array) {
        for core in cores {
            if core.get("stub").is_some_and(matches_ref)
                || core
                    .get("files")
                    .and_then(Value::as_array)
                    .is_some_and(|files| files.iter().any(matches_ref))
            {
                return Some("ipCores");
            }
        }
    }
    None
}

fn find_registered_list_for_relative(
    project: &Map<String, Value>,
    project_root: &Path,
    relative_path: &Path,
) -> Option<&'static str> {
    let target = project_root.join(relative_path);
    if let Ok(canonical) = canonicalize_path(&target)
        && let Some(list) = find_registered_list(project, project_root, &canonical)
    {
        return Some(list);
    }
    let requested = normalized_path(relative_path);
    let matches_ref = |reference: &Value| -> bool {
        disk_reference_path(reference).is_some_and(|registered| {
            paths_equal(
                &normalized_path(Path::new(&registered.replace('\\', "/"))),
                &requested,
            )
        })
    };
    for key in ["sourceFiles", "constraintFiles", "testFiles"] {
        if project
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|files| files.iter().any(matches_ref))
        {
            return Some(key);
        }
    }
    if let Some(cores) = project.get("ipCores").and_then(Value::as_array) {
        for core in cores {
            if core.get("stub").is_some_and(matches_ref)
                || core
                    .get("files")
                    .and_then(Value::as_array)
                    .is_some_and(|files| files.iter().any(matches_ref))
            {
                return Some("ipCores");
            }
        }
    }
    None
}

fn display_import_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| path.display().to_string())
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn save_project_as(
    source_project: impl AsRef<Path>,
    destination_directory: impl AsRef<Path>,
) -> io::Result<PathBuf> {
    let source_project = project_file_path(source_project.as_ref())?;
    let source_root =
        canonicalize_path(source_project.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "Project has no parent.")
        })?)?;
    let destination_directory = destination_directory.as_ref();
    let parent = existing_parent(destination_directory)?;
    let name = destination_directory
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid destination name."))?;
    alchitry_library::validate_project_name(name)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    let destination_directory = parent.join(name);
    if path_exists(&destination_directory)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "Project destination {} already exists.",
                destination_directory.display()
            ),
        ));
    }
    if path_starts_with(&destination_directory, &source_root) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A project cannot be copied into its own directory.",
        ));
    }

    let stage = create_staging_directory(&parent, name)?;
    let staged_project = stage.join(format!("{name}.alp"));
    let result = (|| {
        copy_project_tree(
            &source_root,
            &stage,
            source_project.file_name().unwrap_or_default(),
            true,
        )?;
        let mut json = read_project_json(&source_project)?;
        let project = project_data_mut(&mut json)?;
        rebase_project_references(project, &source_root, &destination_directory)?;
        project.insert("projectName".to_owned(), Value::String(name.to_owned()));
        write_new_json(&staged_project, &mut json)?;
        Ok::<(), io::Error>(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }
    match path_exists(&destination_directory) {
        Ok(false) => {}
        Ok(true) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "Project destination {} already exists.",
                    destination_directory.display()
                ),
            ));
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(error);
        }
    }
    if let Err(error) = fs::rename(&stage, &destination_directory) {
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }
    Ok(destination_directory.join(format!("{name}.alp")))
}

/// Checks a `.alp` project's version and upgrades older compatible projects (`V1.0`–`V1.3`)
/// in place to [`ProjectVersion::LATEST`] (`V1.4`), returning the previous version if an
/// upgrade was performed or `Ok(None)` if the project is already on the latest version.
///
/// Incompatible or newer versions fail immediately with [`io::ErrorKind::InvalidData`]
/// without modifying any files on disk.
pub fn upgrade_project(project_path: impl AsRef<Path>) -> io::Result<Option<ProjectVersion>> {
    upgrade_project_and_read(project_path).map(|(_, _, version)| version)
}

/// Validates and upgrades an `.alp` project if needed, returning the canonical
/// project path, its latest `.alp` JSON text, and the previous version if an
/// upgrade was performed.
pub fn upgrade_project_and_read(
    project_path: impl AsRef<Path>,
) -> io::Result<(PathBuf, String, Option<ProjectVersion>)> {
    let project_path = project_file_path(project_path.as_ref())?;
    let project_root = canonicalize_path(project_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file has no parent directory.",
        )
    })?)?;
    let contents = fs::read_to_string(&project_path)?;
    let mut json: Value = serde_json::from_str(&contents)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let version = {
        let project = project_data_mut(&mut json)?;
        check_project_version(project)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?
    };
    if version.is_latest() {
        return Ok((project_path, contents, None));
    }

    let project = project_data_mut(&mut json)?;
    if version < ProjectVersion::V1_1 && !project.contains_key("ipCores") {
        project.insert("ipCores".to_owned(), Value::Array(Vec::new()));
    }
    if version < ProjectVersion::V1_2 {
        upgrade_v1_1_to_v1_2(project, &project_root)?;
    }
    if version < ProjectVersion::V1_3 {
        upgrade_v1_2_to_v1_3(project);
    }
    write_project_json(&project_path, &mut json)?;
    let upgraded_text = fs::read_to_string(&project_path)?;
    Ok((project_path, upgraded_text, Some(version)))
}

fn upgrade_v1_1_to_v1_2(project: &mut Map<String, Value>, project_root: &Path) -> io::Result<()> {
    for (key, remap_io_ports) in [("sourceFiles", true), ("constraintFiles", false)] {
        let Some(files) = project.get_mut(key).and_then(Value::as_array_mut) else {
            continue;
        };
        for reference in files {
            if let Some(registered) = disk_reference_path(reference).map(str::to_owned) {
                let Some(updated_path) =
                    upgrade_v1_1_disk_file(project_root, &registered, remap_io_ports)?
                else {
                    continue;
                };
                set_disk_reference_path(reference, updated_path);
            } else if let Some((kind, virtual_path)) =
                virtual_reference_path(reference).map(|(k, p)| (k.to_owned(), p.to_owned()))
                && kind == "Component"
            {
                let upgraded = upgrade_component_file_name(&virtual_path);
                if upgraded != virtual_path {
                    set_disk_reference_path(reference, upgraded);
                }
            }
        }
    }
    Ok(())
}

fn upgrade_v1_1_disk_file(
    project_root: &Path,
    registered: &str,
    remap_io_ports: bool,
) -> io::Result<Option<String>> {
    let candidate = resolve_disk_candidate(project_root, registered);
    let Ok(relative) = project_relative_existing_path(project_root, &candidate) else {
        return Ok(None);
    };
    ensure_no_symlink_parents(project_root, &relative)?;
    let old_path = project_root.join(&relative);
    let meta = fs::symlink_metadata(&old_path)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Ok(None);
    }

    let original_content = fs::read_to_string(&old_path)?;
    let upgraded_content = upgrade_camel_case_identifiers(&original_content, remap_io_ports);
    if upgraded_content != original_content {
        fs::write(&old_path, &upgraded_content)?;
    }

    let Some(old_name) = old_path.file_name().and_then(|name| name.to_str()) else {
        return Ok(None);
    };
    let new_name = camel_to_snake_case(old_name);
    if new_name == old_name {
        return Ok(None);
    }
    let new_relative = match relative.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(&new_name),
        _ => PathBuf::from(&new_name),
    };
    ensure_no_symlink_parents(project_root, &new_relative)?;
    let new_path = project_root.join(&new_relative);
    if !new_name.eq_ignore_ascii_case(old_name) && path_exists(&new_path)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "Cannot rename {} to {}: target already exists.",
                old_path.display(),
                new_path.display()
            ),
        ));
    }
    fs::rename(&old_path, &new_path)?;
    Ok(Some(new_relative.to_string_lossy().replace('\\', "/")))
}

fn upgrade_component_file_name(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    match normalized.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/{}", camel_to_snake_case(file)),
        None => camel_to_snake_case(&normalized),
    }
}

fn upgrade_v1_2_to_v1_3(project: &mut Map<String, Value>) {
    let Some(files) = project
        .get_mut("constraintFiles")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for reference in files {
        if let Some((kind, virtual_path)) = virtual_reference_path(reference)
            && kind == "Component"
            && virtual_path.replace('\\', "/") == "Constraints/io.acf"
        {
            set_disk_reference_path(reference, "Constraints/io_v1.acf".to_owned());
        }
    }
}

fn validate_relative_file_path(path: &Path, kind: NewFileKind) -> io::Result<PathBuf> {
    let value = path.to_string_lossy();
    let extension = path.extension().and_then(|extension| extension.to_str());
    let valid_extension = extension
        .is_some_and(|extension| extension.eq_ignore_ascii_case(kind.extension()))
        || (matches!(
            kind,
            NewFileKind::SystemVerilog | NewFileKind::SystemVerilogTest
        ) && extension.is_some_and(|extension| extension.eq_ignore_ascii_case("v")))
        || (kind == NewFileKind::SystemVerilogHeader
            && extension.is_some_and(|extension| extension.eq_ignore_ascii_case("vh")));
    if value.is_empty()
        || (!cfg!(windows) && value.contains('\\'))
        || value.contains(':')
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        || !valid_extension
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "File path must be a safe project-relative .{} path.",
                kind.extension()
            ),
        ));
    }
    Ok(path.to_owned())
}

fn canonicalize_path(path: &Path) -> io::Result<PathBuf> {
    let canonical = path.canonicalize()?;
    if let Some(text) = canonical.to_str() {
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return Ok(PathBuf::from(format!(r"\\{rest}")));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            let bytes = rest.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                return Ok(PathBuf::from(rest));
            }
        }
    }
    Ok(canonical)
}

fn project_file_path(path: &Path) -> io::Result<PathBuf> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Project path {} is not a regular file.", path.display()),
        ));
    }
    if !path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("alp"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Project file must have the .alp extension.",
        ));
    }
    canonicalize_path(path)
}

fn read_project_json(path: &Path) -> io::Result<Value> {
    let contents = fs::read_to_string(path)?;
    let mut json: Value = serde_json::from_str(&contents)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let project = project_data_mut(&mut json)?;
    check_project_version(project)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    Ok(json)
}

fn project_data_mut(json: &mut Value) -> io::Result<&mut Map<String, Value>> {
    let root = json.as_object_mut().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Project JSON root must be an object.",
        )
    })?;
    if root.contains_key("project") {
        root.get_mut("project")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid project object."))
    } else {
        Ok(root)
    }
}

fn ensure_no_registered_collision(project: &Map<String, Value>, path: &Path) -> io::Result<()> {
    let requested = normalized_path(path);
    for key in ["sourceFiles", "constraintFiles", "testFiles"] {
        if let Some(files) = project.get(key).and_then(Value::as_array)
            && files.iter().any(|reference| {
                disk_reference_path(reference).is_some_and(|registered| {
                    paths_equal(
                        &normalized_path(Path::new(&registered.replace('\\', "/"))),
                        &requested,
                    )
                })
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("Project path {} is already registered.", path.display()),
            ));
        }
    }
    if let Some(cores) = project.get("ipCores").and_then(Value::as_array) {
        for core in cores {
            let mut references = Vec::new();
            if let Some(stub) = core.get("stub") {
                references.push(stub);
            }
            if let Some(files) = core.get("files").and_then(Value::as_array) {
                references.extend(files);
            }
            if references.iter().any(|reference| {
                disk_reference_path(reference).is_some_and(|registered| {
                    paths_equal(
                        &normalized_path(Path::new(&registered.replace('\\', "/"))),
                        &requested,
                    )
                })
            }) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("Project path {} is already registered.", path.display()),
                ));
            }
        }
    }
    Ok(())
}

fn disk_reference_path(reference: &Value) -> Option<&str> {
    let file = reference.get("file").unwrap_or(reference);
    if let Some(path) = file.as_str() {
        return Some(path);
    }
    let object = file.as_object()?;
    if object
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind != "DiskFile")
    {
        return None;
    }
    object.get("path")?.as_str()
}

fn register_reference(
    project: &mut Map<String, Value>,
    kind: NewFileKind,
    path: &Path,
) -> io::Result<()> {
    let files = project
        .entry(kind.list_key().to_owned())
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Project field {} must be an array.", kind.list_key()),
            )
        })?;
    files.push(serde_json::json!({
        "file": {
            "type": "DiskFile",
            "path": path.to_string_lossy().replace('\\', "/")
        }
    }));
    Ok(())
}

fn ensure_no_symlink_parents(root: &Path, relative: &Path) -> io::Result<()> {
    let mut current = root.to_owned();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "Project path {} traverses a symbolic link.",
                        current.display()
                    ),
                ));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "Project path parent {} is not a directory.",
                        current.display()
                    ),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn create_parent_directories(
    root: &Path,
    relative: &Path,
    created: &mut Vec<PathBuf>,
) -> io::Result<()> {
    let mut current = root.to_owned();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        current.push(component.as_os_str());
        if !current.exists() {
            match fs::create_dir(&current) {
                Ok(()) => created.push(current.clone()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    remove_empty_directories(created);
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

fn remove_empty_directories(directories: &[PathBuf]) {
    for directory in directories.iter().rev() {
        let _ = fs::remove_dir(directory);
    }
}

fn set_project_version(json: &mut Value) -> io::Result<()> {
    let project = project_data_mut(json)?;
    if let Some(version) = project
        .get("type")
        .and_then(Value::as_str)
        .and_then(ProjectVersion::parse)
    {
        if version < ProjectVersion::V1_1 && !project.contains_key("ipCores") {
            project.insert("ipCores".to_owned(), Value::Array(Vec::new()));
        }
        if version < ProjectVersion::V1_3 {
            upgrade_v1_2_to_v1_3(project);
        }
    }
    project.insert(
        "type".to_owned(),
        Value::String(ProjectVersion::LATEST.to_string()),
    );
    Ok(())
}

fn write_project_json(path: &Path, json: &mut Value) -> io::Result<()> {
    set_project_version(json)?;
    let temporary = write_temporary_json(path, json)?;
    #[cfg(not(windows))]
    {
        if let Err(error) = fs::rename(&temporary, path) {
            let _ = fs::remove_file(temporary);
            return Err(error);
        }
    }
    #[cfg(windows)]
    {
        let backup = unique_sibling_path(path, "backup");
        if let Err(error) = fs::rename(path, &backup) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        if let Err(error) = fs::rename(&temporary, path) {
            let _ = fs::rename(&backup, path);
            let _ = fs::remove_file(temporary);
            return Err(error);
        }
        let _ = fs::remove_file(backup);
    }
    Ok(())
}

fn write_new_json(path: &Path, json: &mut Value) -> io::Result<()> {
    set_project_version(json)?;
    let contents = serde_json::to_vec_pretty(json)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(&contents)?;
    file.sync_all()
}

fn write_temporary_json(path: &Path, json: &Value) -> io::Result<PathBuf> {
    let contents = serde_json::to_vec_pretty(json)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    for _ in 0..100 {
        let temporary = unique_sibling_path(path, "tmp");
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(mut file) => {
                if let Err(error) = file.write_all(&contents).and_then(|_| file.sync_all()) {
                    let _ = fs::remove_file(&temporary);
                    return Err(error);
                }
                return Ok(temporary);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to reserve a temporary project file",
    ))
}

fn unique_sibling_path(path: &Path, suffix: &str) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".{file_name}.{suffix}-{}-{id}", std::process::id()))
}

fn existing_parent(path: &Path) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !parent.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Destination parent {} does not exist.", parent.display()),
        ));
    }
    canonicalize_path(parent)
}

fn path_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn create_staging_directory(parent: &Path, name: &str) -> io::Result<PathBuf> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    for _ in 0..100 {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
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

fn copy_project_tree(
    source: &Path,
    destination: &Path,
    project_file: &std::ffi::OsStr,
    is_project_root: bool,
) -> io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let source_path = entry.path();
        let name = entry.file_name();
        if is_project_root
            && name == project_file
            && source_path
                .extension()
                .and_then(|extension| extension.to_str())
                == Some("alp")
        {
            continue;
        }
        let relative = source_path
            .strip_prefix(source)
            .expect("walked path is below project root");
        if is_generated_project_asset(relative) {
            continue;
        }
        let metadata = fs::symlink_metadata(&source_path)?;
        if metadata.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Project copy cannot safely include symbolic link {}.",
                    source_path.display()
                ),
            ));
        }
        let destination_path = destination.join(&name);
        if metadata.is_dir() {
            fs::create_dir(&destination_path)?;
            copy_project_tree(&source_path, &destination_path, project_file, false)?;
        } else if metadata.is_file() {
            fs::copy(source_path, destination_path)?;
        }
    }
    Ok(())
}

fn is_generated_project_asset(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component.as_os_str().to_string_lossy().as_ref(),
            ".git"
                | "target"
                | "build"
                | "out"
                | ".cache"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".ruff_cache"
                | "__pycache__"
                | ".Xil"
                | ".runs"
        )
    }) || path
        .extension()
        .is_some_and(|extension| matches!(extension.to_string_lossy().as_ref(), "pyc" | "pyo"))
}

fn rebase_project_references(
    project: &mut Map<String, Value>,
    source_root: &Path,
    destination_root: &Path,
) -> io::Result<()> {
    for key in ["sourceFiles", "constraintFiles", "testFiles"] {
        if let Some(files) = project.get_mut(key).and_then(Value::as_array_mut) {
            for reference in files {
                rebase_file_reference(reference, source_root, destination_root)?;
            }
        }
    }
    if let Some(cores) = project.get_mut("ipCores").and_then(Value::as_array_mut) {
        for core in cores {
            if let Some(stub) = core.get_mut("stub") {
                rebase_file_reference(stub, source_root, destination_root)?;
            }
            if let Some(files) = core.get_mut("files").and_then(Value::as_array_mut) {
                for file in files {
                    rebase_file_reference(file, source_root, destination_root)?;
                }
            }
        }
    }
    Ok(())
}

fn rebase_file_reference(
    reference: &mut Value,
    source_root: &Path,
    destination_root: &Path,
) -> io::Result<()> {
    let file = if reference.get("file").is_some() {
        reference
            .get_mut("file")
            .expect("file field exists after checking it")
    } else {
        reference
    };
    let is_string = file.is_string();
    let Some(path_value) = (if let Some(path) = file.as_str() {
        Some(path.to_owned())
    } else {
        let Some(object) = file.as_object() else {
            return Ok(());
        };
        if object
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind != "DiskFile")
        {
            return Ok(());
        }
        object
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }) else {
        return Ok(());
    };
    let normalized_value = if cfg!(windows) {
        path_value.clone()
    } else {
        path_value.replace('\\', "/")
    };
    let original = PathBuf::from(&normalized_value);
    let target = if original.is_absolute() {
        original
    } else {
        source_root.join(original)
    };
    let target = canonicalize_path(&target).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "Unable to preserve project reference {}: {error}",
                target.display()
            ),
        )
    })?;
    let rebased = if target.starts_with(source_root) {
        target
            .strip_prefix(source_root)
            .expect("checked prefix")
            .to_owned()
    } else {
        relative_path(destination_root, &target).unwrap_or(target)
    };
    let rebased = rebased.to_string_lossy().replace('\\', "/");
    if is_string {
        *file = Value::String(rebased);
    } else if let Some(object) = file.as_object_mut()
        && let Some(path) = object.get_mut("path")
    {
        *path = Value::String(rebased);
    }
    Ok(())
}

fn relative_path(from: &Path, to: &Path) -> Option<PathBuf> {
    let from = from.components().collect::<Vec<_>>();
    let to = to.components().collect::<Vec<_>>();
    let common = from
        .iter()
        .zip(&to)
        .take_while(|(left, right)| left == right)
        .count();
    if common == 0 {
        return None;
    }
    let mut result = PathBuf::new();
    for component in &from[common..] {
        if matches!(component, Component::Normal(_)) {
            result.push("..");
        }
    }
    for component in &to[common..] {
        result.push(component.as_os_str());
    }
    Some(result)
}

fn normalized_path(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::CurDir => None,
            Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_owned()),
            Component::RootDir => Some("/".to_owned()),
            Component::Prefix(prefix) => Some(prefix.as_os_str().to_string_lossy().into_owned()),
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn paths_equal(left: &str, right: &str) -> bool {
    #[cfg(windows)]
    {
        left.eq_ignore_ascii_case(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn path_starts_with(path: &Path, base: &Path) -> bool {
    let path_components = path.components().collect::<Vec<_>>();
    let base_components = base.components().collect::<Vec<_>>();
    path_components.len() >= base_components.len()
        && path_components
            .iter()
            .zip(base_components.iter())
            .all(|(path, base)| {
                #[cfg(windows)]
                {
                    path.as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&base.as_os_str().to_string_lossy())
                }
                #[cfg(not(windows))]
                {
                    path == base
                }
            })
}

fn project_relative_existing_path(project_root: &Path, target: &Path) -> io::Result<PathBuf> {
    let resolved = if target.is_absolute() {
        target.to_owned()
    } else {
        project_root.join(target)
    };
    let canonical = canonicalize_path(&resolved)?;
    let relative = canonical.strip_prefix(project_root).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Project file {} is outside the project directory.",
                target.display()
            ),
        )
    })?;
    if relative.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid project file path.",
        ));
    }
    Ok(relative.to_owned())
}

fn validate_rename_file_name(new_name: &str, old_relative: &Path) -> io::Result<String> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Enter a file name.",
        ));
    }
    if trimmed.contains(['/', '\\']) || trimmed.contains([':', '<', '>', '"', '|', '?', '*']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Enter a file name without path separators or reserved characters.",
        ));
    }
    if trimmed.ends_with(['.', ' ']) || trimmed.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "File names cannot end with a dot or space.",
        ));
    }
    let old_ext = old_relative
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let (stem, extension) = match trimmed.rsplit_once('.') {
        Some((stem, supplied)) if !supplied.is_empty() => {
            let old_lower = old_ext.to_ascii_lowercase();
            let supplied_lower = supplied.to_ascii_lowercase();
            let compatible = supplied_lower == old_lower
                || (matches!(old_lower.as_str(), "sv" | "v")
                    && matches!(supplied_lower.as_str(), "sv" | "v"))
                || (matches!(old_lower.as_str(), "svh" | "vh")
                    && matches!(supplied_lower.as_str(), "svh" | "vh"));
            if !compatible {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("This file requires the .{old_ext} extension."),
                ));
            }
            (stem, supplied)
        }
        _ => (trimmed, old_ext),
    };
    if stem.is_empty()
        || !stem
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
        || stem
            .chars()
            .next()
            .is_some_and(|character| !character.is_ascii_alphabetic() && character != '_')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Use a name starting with a letter or underscore, followed by letters, digits, or underscores.",
        ));
    }
    if matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "This name is reserved by Windows.",
        ));
    }
    Ok(if extension.is_empty() {
        stem.to_owned()
    } else {
        format!("{stem}.{extension}")
    })
}

fn replace_registered_disk_path(
    project: &mut Map<String, Value>,
    project_root: &Path,
    old_target: &Path,
    new_relative: &Path,
) -> io::Result<bool> {
    let old_canonical = canonicalize_path(old_target)?;
    let new_value = new_relative.to_string_lossy().replace('\\', "/");
    for key in ["sourceFiles", "constraintFiles", "testFiles"] {
        let Some(files) = project.get_mut(key).and_then(Value::as_array_mut) else {
            continue;
        };
        for reference in files {
            let Some(registered) = disk_reference_path(reference) else {
                continue;
            };
            let candidate = resolve_disk_candidate(project_root, registered);
            let matches = canonicalize_path(&candidate)
                .is_ok_and(|canonical| canonical == old_canonical)
                || paths_equal(
                    &normalized_path(&candidate),
                    &normalized_path(&old_canonical),
                );
            if matches {
                set_disk_reference_path(reference, new_value);
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn remove_registered_reference(
    project: &mut Map<String, Value>,
    project_root: &Path,
    target: &Path,
) -> io::Result<Option<Option<PathBuf>>> {
    let target_string = target.to_string_lossy();
    let target_resolved = if target.is_absolute() {
        target.to_owned()
    } else {
        project_root.join(target)
    };
    let target_canonical = canonicalize_path(&target_resolved).ok();
    let target_is_in_project = target_canonical
        .as_ref()
        .is_some_and(|canonical| path_starts_with(canonical, project_root))
        || (target.is_absolute() && path_starts_with(target, project_root));
    for key in ["sourceFiles", "constraintFiles", "testFiles"] {
        let Some(files) = project.get_mut(key).and_then(Value::as_array_mut) else {
            continue;
        };
        let mut removed_index = None;
        let mut disk_path_to_delete = None;
        for (index, reference) in files.iter().enumerate() {
            if let Some(registered) = disk_reference_path(reference) {
                let candidate = resolve_disk_candidate(project_root, registered);
                let matches = target_canonical.as_ref().is_some_and(|canonical| {
                    canonicalize_path(&candidate).is_ok_and(|resolved| resolved == *canonical)
                }) || paths_equal(
                    &normalized_path(&candidate),
                    &normalized_path(&target_resolved),
                );
                if matches {
                    removed_index = Some(index);
                    disk_path_to_delete = Some(canonicalize_path(&candidate).unwrap_or(candidate));
                    break;
                }
            }
        }
        if removed_index.is_none() {
            for (index, reference) in files.iter().enumerate() {
                if let Some((kind, virtual_path)) = virtual_reference_path(reference)
                    && kind == "Component"
                    && component_reference_matches(
                        virtual_path,
                        &target_string,
                        target_is_in_project,
                    )
                {
                    removed_index = Some(index);
                    disk_path_to_delete = None;
                    break;
                }
            }
        }
        if let Some(index) = removed_index {
            files.remove(index);
            return Ok(Some(disk_path_to_delete));
        }
    }
    Ok(None)
}

fn component_file_name(path: &Path) -> io::Result<String> {
    let raw = path.to_string_lossy();
    let name = if let Some(rest) = raw.strip_prefix("alchitry-component:/") {
        rest.rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_owned()
    } else {
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned()
    };
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Invalid component file name in {}.", path.display()),
        ));
    }
    Ok(name)
}

fn component_file_kind(file_name: &str) -> io::Result<NewFileKind> {
    match Path::new(file_name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("luc") => Ok(NewFileKind::Lucid),
        Some("sv" | "v") => Ok(NewFileKind::SystemVerilog),
        Some("svh" | "vh") => Ok(NewFileKind::SystemVerilogHeader),
        Some("acf") => Ok(NewFileKind::Acf),
        Some("xdc") => Ok(NewFileKind::Xdc),
        Some("pcf") => Ok(NewFileKind::Pcf),
        Some("sdc") => Ok(NewFileKind::Sdc),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Unsupported component file type for {file_name}."),
        )),
    }
}

fn component_reference_matches(
    virtual_path: &str,
    target_string: &str,
    target_is_in_project: bool,
) -> bool {
    let normalized_virtual = virtual_path.replace('\\', "/");
    let normalized_target = target_string.replace('\\', "/");
    normalized_target
        .strip_prefix("alchitry-component:/")
        .is_some_and(|rest| rest == normalized_virtual)
        || normalized_target == normalized_virtual
        || (!target_is_in_project && normalized_target.ends_with(&format!("/{normalized_virtual}")))
}

fn replace_component_with_disk_reference(
    project: &mut Map<String, Value>,
    project_root: &Path,
    component_path: &Path,
    kind: NewFileKind,
    relative_path: &Path,
) -> io::Result<bool> {
    let target_string = component_path.to_string_lossy();
    let target_resolved = if component_path.is_absolute() {
        component_path.to_owned()
    } else {
        project_root.join(component_path)
    };
    let target_canonical = canonicalize_path(&target_resolved).ok();
    let target_is_in_project = target_canonical
        .as_ref()
        .is_some_and(|canonical| path_starts_with(canonical, project_root))
        || (component_path.is_absolute() && path_starts_with(component_path, project_root));

    let target_list_key = kind.list_key();
    let mut found = false;
    let mut was_top = false;
    let mut insert_index = None;

    for key in ["sourceFiles", "constraintFiles", "testFiles"] {
        let Some(files) = project.get_mut(key).and_then(Value::as_array_mut) else {
            continue;
        };
        let mut index = 0;
        let mut kept = Vec::with_capacity(files.len());
        for reference in files.drain(..) {
            let matches =
                virtual_reference_path(&reference).is_some_and(|(ref_kind, virtual_path)| {
                    ref_kind == "Component"
                        && component_reference_matches(
                            virtual_path,
                            &target_string,
                            target_is_in_project,
                        )
                });
            if matches {
                found = true;
                if reference.get("top").and_then(Value::as_bool) == Some(true) {
                    was_top = true;
                }
                if key == target_list_key && insert_index.is_none() {
                    insert_index = Some(index);
                }
            } else {
                kept.push(reference);
                index += 1;
            }
        }
        *files = kept;
    }

    if !found {
        return Ok(false);
    }

    let mut entry = serde_json::json!({
        "file": {
            "type": "DiskFile",
            "path": relative_path.to_string_lossy().replace('\\', "/")
        }
    });
    if was_top && let Some(object) = entry.as_object_mut() {
        object.insert("top".to_owned(), Value::Bool(true));
    }
    let files = project
        .entry(target_list_key.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Project field {target_list_key} must be an array."),
            )
        })?;
    if let Some(index) = insert_index {
        files.insert(index.min(files.len()), entry);
    } else {
        files.push(entry);
    }
    Ok(true)
}

fn resolve_disk_candidate(project_root: &Path, registered: &str) -> PathBuf {
    let normalized = if cfg!(windows) {
        registered.to_owned()
    } else {
        registered.replace('\\', "/")
    };
    let path = PathBuf::from(normalized);
    if path.is_absolute() {
        path
    } else {
        project_root.join(path)
    }
}

fn set_disk_reference_path(reference: &mut Value, new_value: String) {
    let file = if reference.get("file").is_some() {
        reference
            .get_mut("file")
            .expect("file field exists after checking it")
    } else {
        reference
    };
    if file.is_string() {
        *file = Value::String(new_value);
    } else if let Some(object) = file.as_object_mut() {
        object.insert("path".to_owned(), Value::String(new_value));
    }
}

fn virtual_reference_path(reference: &Value) -> Option<(&str, &str)> {
    let file = reference.get("file").unwrap_or(reference);
    let object = file.as_object()?;
    let kind = object.get("type")?.as_str()?;
    if kind == "DiskFile" {
        return None;
    }
    let path = object.get("path")?.as_str()?;
    Some((kind, path))
}
