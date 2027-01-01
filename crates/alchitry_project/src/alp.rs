use std::{
    fs,
    path::{Path, PathBuf},
};

use alchitry_boards::Board;
use alchitry_diagnostics::{Diagnostic, FileId, Label, Origin, Severity};
use alchitry_library::ComponentLibrary;
use lucid_analysis::parse_file;
use lucid_syntax::ast;
use salsa::Setter as _;
use serde_json::Value;
use text_size::{TextRange, TextSize};

use crate::{
    FileRole, Language, ProjectVersion, ProjectVersionError, Workspace, WorkspaceFile,
    check_project_version,
};

const INVALID_JSON: &str = "P0001";
const INVALID_PROJECT: &str = "P0002";
pub const UNSUPPORTED_VERSION: &str = "P0003";
const UNKNOWN_BOARD: &str = "P0004";
const MISSING_FILE: &str = "P0005";
const MISSING_TOP: &str = "P0006";
const MULTIPLE_TOPS: &str = "P0007";
const TOP_WITHOUT_MODULE: &str = "P0008";
const UNKNOWN_TOP: &str = "P0009";
const MISSING_IP_STUB: &str = "P0010";
const MISSING_IP_XCI: &str = "P0011";
pub const IP_PART_MISMATCH: &str = "P0012";
const INVALID_XCI: &str = "P0013";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectFileInfo {
    pub id: FileId,
    pub path: PathBuf,
    pub language: Language,
    pub role: FileRole,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IpCoreInfo {
    pub name: String,
    pub stub: Option<FileId>,
    pub xci: Option<PathBuf>,
    pub xci_file: Option<FileId>,
    pub files: Vec<PathBuf>,
    pub vlnv: Option<String>,
    pub part: Option<String>,
    pub sim_sources: Vec<PathBuf>,
    pub generated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectInfo {
    pub path: PathBuf,
    pub version: Option<ProjectVersion>,
    pub name: String,
    pub board: Option<Board>,
    pub top: Option<String>,
    pub top_file: Option<FileId>,
    pub files: Vec<ProjectFileInfo>,
    pub ip_cores: Vec<IpCoreInfo>,
    pub candidates: Vec<PathBuf>,
    pub bitstream_xdc: Option<String>,
    pub sv_defines: Vec<(String, String)>,
    pub sv_include_dirs: Vec<PathBuf>,
}

#[derive(Clone)]
struct TopCandidate {
    file: FileId,
    path: PathBuf,
    range: TextRange,
}

impl Workspace {
    pub fn load_project(
        &mut self,
        path: impl Into<PathBuf>,
        text: impl Into<String>,
        component_library: &ComponentLibrary,
    ) -> ProjectInfo {
        let path = path.into();
        let text = text.into();
        self.cached_symbols = None;
        self.constraint_cache = None;
        self.project_default_top = None;
        self.top_override = None;
        self.board = None;
        self.bitstream_xdc = None;
        self.sv_defines.clear();
        self.sv_include_dirs.clear();
        self.sv_input_revision = self.sv_input_revision.wrapping_add(1);
        self.project_root = path.parent().map(Path::to_path_buf);
        self.project_info = None;
        if self.project.top(&self.db).is_some() {
            self.project.set_top(&mut self.db).to(None);
        }
        self.project_load_diagnostics.clear();
        self.component_library = component_library.clone();

        let alp_file = self
            .upsert_file(path.clone(), text.clone(), FileRole::Source)
            .unwrap_or(FileId(0));
        let root = match serde_json::from_str::<Value>(&text) {
            Ok(value) => value,
            Err(error) => {
                return self.finish_failed_project_load(
                    path,
                    project_diagnostic(
                        Severity::Error,
                        INVALID_JSON,
                        format!("Invalid project JSON: {error}"),
                        alp_file,
                        json_error_range(&text, &error),
                    ),
                );
            }
        };
        let Some(project) = root.get("project").unwrap_or(&root).as_object() else {
            return self.finish_failed_project_load(
                path,
                project_diagnostic(
                    Severity::Error,
                    INVALID_PROJECT,
                    "Project JSON must contain a project object or a ProjectData object.",
                    alp_file,
                    TextRange::new(TextSize::from(0), TextSize::from(text.len() as u32)),
                ),
            );
        };

        let version = match check_project_version(project) {
            Ok(version) => version,
            Err(error) => {
                let range = version_error_range(&text, &error);
                return self.finish_failed_project_load(
                    path,
                    project_diagnostic(
                        Severity::Error,
                        UNSUPPORTED_VERSION,
                        error.to_string(),
                        alp_file,
                        range,
                    ),
                );
            }
        };

        let project_name = project
            .get("projectName")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                path.file_stem()
                    .and_then(|name| name.to_str())
                    .unwrap_or("Project")
                    .to_owned()
            });
        let board_name = project.get("board").and_then(Value::as_str);
        let board = board_name.and_then(Board::from_name);
        if let Some(board_name) = board_name
            && board.is_none()
        {
            self.project_load_diagnostics.push(project_diagnostic(
                Severity::Error,
                UNKNOWN_BOARD,
                format!(
                    "Unknown board \"{board_name}\". Select a supported Alchitry board in Project Settings."
                ),
                alp_file,
                string_value_range(&text, board_name),
            ));
        }
        self.board = board;
        self.sync_primitive_stubs();

        let base = path.parent().unwrap_or_else(|| Path::new("."));
        let mut files = Vec::new();
        let mut tops = Vec::new();
        let mut ip_cores = Vec::new();
        let explicit_top = project
            .get("top")
            .and_then(Value::as_str)
            .map(str::to_owned);

        if let Some(source_files) = project.get("sourceFiles").and_then(Value::as_array) {
            for source in source_files {
                let top_marker = source.get("top").and_then(Value::as_bool).unwrap_or(false);
                let candidate = self.load_reference(
                    source,
                    base,
                    FileRole::Source,
                    version,
                    false,
                    &text,
                    alp_file,
                );
                if let Some(file) = candidate {
                    files.push(project_file_info(&file));
                    if top_marker {
                        tops.push(TopCandidate {
                            file: file.id,
                            path: file.path.clone(),
                            range: reference_path_range(&text, source),
                        });
                    }
                }
            }
        }

        if version >= ProjectVersion::V1_3
            && let Some(test_files) = project.get("testFiles").and_then(Value::as_array)
        {
            for test_file in test_files {
                if let Some(file) = self.load_reference(
                    test_file,
                    base,
                    FileRole::Test,
                    version,
                    false,
                    &text,
                    alp_file,
                ) {
                    files.push(project_file_info(&file));
                }
            }
        }

        if let Some(constraint_files) = project.get("constraintFiles").and_then(Value::as_array) {
            for source in constraint_files {
                if let Some(file) = self.load_reference(
                    source,
                    base,
                    FileRole::Source,
                    version,
                    true,
                    &text,
                    alp_file,
                ) {
                    files.push(project_file_info(&file));
                }
            }
        }

        if version >= ProjectVersion::V1_1
            && let Some(cores) = project.get("ipCores").and_then(Value::as_array)
        {
            for core in cores {
                let name = core
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("IP core")
                    .to_owned();
                let core_range = string_value_range(&text, &name);
                let stub = core
                    .get("stub")
                    .filter(|stub| !stub.is_null())
                    .and_then(|stub| {
                        self.load_reference(
                            stub,
                            base,
                            FileRole::IpStub,
                            version,
                            false,
                            &text,
                            alp_file,
                        )
                    })
                    .map(|file| {
                        files.push(project_file_info(&file));
                        file.id
                    });
                if stub.is_none() {
                    self.project_load_diagnostics.push(project_diagnostic(
                        Severity::Error,
                        MISSING_IP_STUB,
                        format!("IP core \"{name}\" is missing its stub file."),
                        alp_file,
                        core_range,
                    ));
                }

                let mut core_files = Vec::new();
                let mut xci = None;
                let mut xci_file = None;
                let mut vlnv = None;
                let mut part = None;
                if let Some(stub) = core.get("stub")
                    && let (_, Some(stub_path)) = file_reference(stub)
                {
                    let stub_path = resolve_path(base, &stub_path);
                    if !stub_path
                        .to_string_lossy()
                        .starts_with("alchitry-component:")
                    {
                        core_files.push(stub_path);
                    }
                }
                if let Some(core_sources) = core.get("files").and_then(Value::as_array) {
                    for source in core_sources {
                        let (_, Some(source_path)) = file_reference(source) else {
                            continue;
                        };
                        let source_path = resolve_path(base, &source_path);
                        if source_path
                            .extension()
                            .is_some_and(|extension| extension == "xci")
                            && xci.is_none()
                        {
                            xci = Some(source_path.clone());
                        }
                        core_files.push(source_path);
                    }
                }
                if let Some(xci_path) = &xci {
                    match fs::read_to_string(xci_path) {
                        Ok(xci_text) => {
                            xci_file = self
                                .upsert_file(xci_path.clone(), xci_text.clone(), FileRole::IpCore)
                                .ok();
                            match super::xci::parse(&xci_text) {
                                Ok(metadata) => {
                                    vlnv = metadata.vlnv;
                                    part = metadata.part;
                                }
                                Err(error) => {
                                    self.project_load_diagnostics.push(project_diagnostic(
                                        Severity::Error,
                                        INVALID_XCI,
                                        format!(
                                            "Unable to parse IP core XCI {}: {error}",
                                            xci_path.display()
                                        ),
                                        alp_file,
                                        reference_path_range_for_path(&text, base, xci_path),
                                    ))
                                }
                            }
                        }
                        Err(error) => self.project_load_diagnostics.push(project_diagnostic(
                            Severity::Error,
                            MISSING_FILE,
                            format!("Unable to read IP core XCI {}: {error}", xci_path.display()),
                            alp_file,
                            reference_path_range_for_path(&text, base, xci_path),
                        )),
                    }
                } else {
                    self.project_load_diagnostics.push(project_diagnostic(
                        Severity::Error,
                        MISSING_IP_XCI,
                        format!("IP core \"{name}\" is missing its XCI file."),
                        alp_file,
                        core_range,
                    ));
                }
                let search_directory = xci
                    .as_deref()
                    .and_then(Path::parent)
                    .or_else(|| core_files.iter().find_map(|file| file.parent()));
                let discovered = search_directory
                    .map(|directory| super::xci::inspect_simulation_files(directory, &name))
                    .unwrap_or_default();
                let sim_sources = discovered
                    .iter()
                    .filter(|file| {
                        file.file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|file_name| {
                                file_name.eq_ignore_ascii_case(&format!("{name}_sim_netlist.v"))
                            })
                            || file
                                .extension()
                                .and_then(|extension| extension.to_str())
                                .is_some_and(|extension| {
                                    matches!(
                                        extension.to_ascii_lowercase().as_str(),
                                        "v" | "sv" | "vh" | "svh"
                                    )
                                })
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                let generated = sim_sources.iter().any(|file| {
                    file.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|file_name| {
                            file_name.eq_ignore_ascii_case(&format!("{name}_sim_netlist.v"))
                        })
                });
                core_files.extend(discovered);
                core_files.sort();
                core_files.dedup();
                ip_cores.push(IpCoreInfo {
                    name,
                    stub,
                    xci,
                    xci_file,
                    files: core_files,
                    vlnv,
                    part,
                    sim_sources,
                    generated,
                });
            }
        }

        let sv_defines = parse_alp_defines(project.get("defines"));
        let sv_include_dirs = parse_alp_include_dirs(project.get("includeDirs"), base);
        self.sv_defines = sv_defines.clone();
        self.sv_include_dirs = sv_include_dirs.clone();
        self.sv_input_revision = self.sv_input_revision.wrapping_add(1);

        let keep = files
            .iter()
            .map(|file| file.path.clone())
            .chain(ip_cores.iter().filter_map(|core| core.xci.clone()))
            .chain(std::iter::once(path.clone()))
            .collect::<std::collections::HashSet<_>>();
        self.prune_project_files(&keep);
        self.refresh_sv_analysis();
        let externals = self.sync_external_modules();
        self.sync_lucid_project_inputs(externals);

        let mut selected_top_file = tops.first().map(|candidate| candidate.file);
        if tops.len() > 1 {
            let first = &tops[0];
            for extra in tops.iter().skip(1) {
                self.project_load_diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    code: MULTIPLE_TOPS,
                    message: "Multiple top files are selected in the project. Keep '\"top\": true' on only one source file.".to_owned(),
                    file: alp_file,
                    range: extra.range,
                    labels: vec![Label {
                        file: alp_file,
                        range: first.range,
                        message: format!("first top file: {}", first.path.display()),
                    }],
                    notes: Vec::new(),
                    origin: Origin::Project,
                });
            }
        }
        if selected_top_file.is_none() && explicit_top.is_none() {
            self.project_load_diagnostics.push(project_diagnostic(
                Severity::Error,
                MISSING_TOP,
                "No top source file is selected in the project. Mark one source file as the top module.",
                alp_file,
                key_value_range(&text, "sourceFiles"),
            ));
        }

        let top_name = if let Some(explicit_top) = explicit_top.as_deref() {
            let found = self.find_module_by_name(explicit_top);
            if found.is_none() {
                self.project_load_diagnostics.push(project_diagnostic(
                    Severity::Error,
                    UNKNOWN_TOP,
                    format!(
                        "Top module \"{explicit_top}\" was not found. Check the module name or update the project's top setting."
                    ),
                    alp_file,
                    string_value_range(&text, explicit_top),
                ));
            } else {
                selected_top_file = found.as_ref().map(|(file, _)| *file);
            }
            found.map(|(_, name)| name)
        } else {
            selected_top_file.and_then(|file| {
                self.first_module_in_file(file).or_else(|| {
                    let candidate = tops.iter().find(|candidate| candidate.file == file)?;
                    self.project_load_diagnostics.push(project_diagnostic(
                        Severity::Error,
                        TOP_WITHOUT_MODULE,
                        format!(
                            "Top source file {} does not contain a module declaration. Add a module or select a different top file.",
                            candidate.path.display()
                        ),
                        alp_file,
                        candidate.range,
                    ));
                    None
                })
            })
        };

        let bitstream_xdc = (version >= ProjectVersion::V1_4)
            .then(|| {
                project
                    .get("bitstreamXdc")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .flatten();
        self.bitstream_xdc = bitstream_xdc.clone();
        self.project_default_top = top_name.clone();
        self.top_override = None;
        self.apply_effective_top();
        let top_file = selected_top_file;
        let info = ProjectInfo {
            path: path.clone(),
            version: Some(version),
            name: project_name,
            board,
            top: top_name,
            top_file,
            files,
            ip_cores,
            candidates: project_candidates(&path),
            bitstream_xdc,
            sv_defines,
            sv_include_dirs,
        };
        self.project_info = Some(info.clone());
        self.constraint_cache = None;
        info
    }

    fn finish_failed_project_load(&mut self, path: PathBuf, diagnostic: Diagnostic) -> ProjectInfo {
        self.sync_primitive_stubs();
        self.prune_project_files(&[path.clone()].into_iter().collect());
        self.refresh_sv_analysis();
        let externals = self.sync_external_modules();
        self.sync_lucid_project_inputs(externals);
        self.project_load_diagnostics.push(diagnostic);
        let info = ProjectInfo {
            path: path.clone(),
            version: None,
            name: path
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("Project")
                .to_owned(),
            board: None,
            top: None,
            top_file: None,
            files: Vec::new(),
            ip_cores: Vec::new(),
            candidates: project_candidates(&path),
            bitstream_xdc: None,
            sv_defines: Vec::new(),
            sv_include_dirs: Vec::new(),
        };
        self.project_info = Some(info.clone());
        info
    }

    fn prune_project_files(&mut self, keep: &std::collections::HashSet<PathBuf>) {
        let removed = self
            .files
            .keys()
            .filter(|path| {
                !keep.contains(*path)
                    && self
                        .files
                        .get(*path)
                        .is_some_and(|file| file.role != FileRole::Primitive)
            })
            .cloned()
            .collect::<Vec<_>>();
        for path in removed {
            self.remove_file(&path);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn load_reference(
        &mut self,
        reference: &Value,
        base: &Path,
        default_role: FileRole,
        version: ProjectVersion,
        is_constraint: bool,
        alp_text: &str,
        alp_file: FileId,
    ) -> Option<WorkspaceFile> {
        let (kind, path) = file_reference(reference);
        let source_path = path.clone().unwrap_or_default();
        let range = string_value_range(alp_text, &source_path);
        let role = default_role;
        let loaded = match kind.as_deref() {
            Some("Component") => {
                let role = match default_role {
                    FileRole::Extern
                    | FileRole::IpStub
                    | FileRole::IpCore
                    | FileRole::Primitive => default_role,
                    FileRole::Test => FileRole::Test,
                    FileRole::Source | FileRole::Library => FileRole::Library,
                };
                let lookup_path = if is_constraint
                    && version < ProjectVersion::V1_3
                    && source_path.replace('\\', "/") == "Constraints/io.acf"
                {
                    "Constraints/io_v1.acf"
                } else {
                    source_path.as_str()
                };
                let Some(component) = self.component_library.find(lookup_path) else {
                    self.project_load_diagnostics.push(project_diagnostic(
                        Severity::Error,
                        MISSING_FILE,
                        format!(
                            "Component \"{source_path}\" was not found in the component library."
                        ),
                        alp_file,
                        range,
                    ));
                    return None;
                };
                (PathBuf::from(component.path), component.text, role)
            }
            Some("DiskFile") | None => {
                let Some(path) = path else {
                    self.project_load_diagnostics.push(project_diagnostic(
                        Severity::Error,
                        INVALID_PROJECT,
                        "DiskFile is missing its path.",
                        alp_file,
                        range,
                    ));
                    return None;
                };
                let path = resolve_path(base, &path);
                match fs::read_to_string(&path) {
                    Ok(text) => (path, text, role),
                    Err(error) => {
                        self.project_load_diagnostics.push(project_diagnostic(
                            Severity::Error,
                            MISSING_FILE,
                            format!("Unable to read project file {}: {error}", path.display()),
                            alp_file,
                            range,
                        ));
                        return None;
                    }
                }
            }
            Some(other) => {
                self.project_load_diagnostics.push(project_diagnostic(
                    Severity::Error,
                    INVALID_PROJECT,
                    format!("Unsupported project file type \"{other}\"."),
                    alp_file,
                    range,
                ));
                return None;
            }
        };
        match self.upsert_file(loaded.0.clone(), loaded.1, loaded.2) {
            Ok(id) => self.file(id).cloned(),
            Err(error) => {
                self.project_load_diagnostics.push(project_diagnostic(
                    Severity::Error,
                    INVALID_PROJECT,
                    format!("Unsupported project file {}: {error}", loaded.0.display()),
                    alp_file,
                    range,
                ));
                None
            }
        }
    }

    fn first_module_in_file(&self, file: FileId) -> Option<String> {
        let source = self.file(file)?;
        match source.language {
            Language::Lucid => {
                parse_file(&self.db, source.source)
                    .tree()
                    .items()
                    .find_map(|item| match item {
                        ast::Item::Module(module) => module.name().map(|name| name.text()),
                        ast::Item::HlsModule(module) => module.name().map(|name| name.text()),
                        ast::Item::Global(_) => None,
                    })
            }
            Language::SystemVerilog | Language::SystemVerilogHeader => self
                .cached_sv_analysis
                .modules
                .iter()
                .filter(|module| module.file == file)
                .min_by_key(|module| module.name_range.start())
                .map(|module| module.name.clone()),
            _ => None,
        }
    }

    pub(super) fn find_module_by_name(&self, name: &str) -> Option<(FileId, String)> {
        self.files.values().find_map(|file| {
            let candidate = match file.language {
                Language::Lucid => {
                    parse_file(&self.db, file.source)
                        .tree()
                        .items()
                        .find_map(|item| match item {
                            ast::Item::Module(module)
                                if module
                                    .name()
                                    .is_some_and(|module_name| module_name.text() == name) =>
                            {
                                Some(name.to_owned())
                            }
                            ast::Item::HlsModule(module)
                                if module
                                    .name()
                                    .is_some_and(|module_name| module_name.text() == name) =>
                            {
                                Some(name.to_owned())
                            }
                            _ => None,
                        })
                }
                Language::SystemVerilog | Language::SystemVerilogHeader => self
                    .cached_sv_analysis
                    .modules
                    .iter()
                    .find(|module| module.file == file.id && module.name == name)
                    .map(|module| module.name.clone()),
                _ => None,
            }?;
            Some((file.id, candidate))
        })
    }

    pub(super) fn ip_core_part_diagnostics(&self) -> Vec<Diagnostic> {
        let (Some(board), Some(info)) = (self.board, self.project_info.as_ref()) else {
            return Vec::new();
        };
        let Some(alp) = self.files.get(&info.path) else {
            return Vec::new();
        };
        let alp_file = alp.id;
        let alp_text = &alp.text;
        let base = info.path.parent().unwrap_or_else(|| Path::new("."));
        info.ip_cores
            .iter()
            .filter_map(|core| {
                let part = core.part.as_deref()?;
                let (file, range) = core
                    .xci_file
                    .and_then(|id| self.file(id))
                    .map(|xci| (xci.id, xci_part_range(&xci.text, part)))
                    .unwrap_or_else(|| {
                        (
                            alp_file,
                            core.xci
                                .as_deref()
                                .map(|path| reference_path_range_for_path(alp_text, base, path))
                                .unwrap_or_else(|| string_value_range(alp_text, &core.name)),
                        )
                    });
                (!same_part(board.fpga_part(), part)).then(|| Diagnostic {
                    severity: Severity::Error,
                    code: IP_PART_MISMATCH,
                    message: format!(
                        "IP core \"{}\" targets FPGA part \"{part}\", which does not match the selected board's FPGA (\"{}\"). Regenerate the IP core for this board.",
                        core.name,
                        board.fpga_part()
                    ),
                    file,
                    range,
                    labels: Vec::new(),
                    notes: Vec::new(),
                    origin: Origin::Project,
                })
            })
            .collect()
    }
}

fn project_file_info(file: &WorkspaceFile) -> ProjectFileInfo {
    ProjectFileInfo {
        id: file.id,
        path: file.path.clone(),
        language: file.language,
        role: file.role,
    }
}

fn file_reference(reference: &Value) -> (Option<String>, Option<String>) {
    let file = reference.get("file").unwrap_or(reference);
    if let Some(path) = file.as_str() {
        return (None, Some(path.to_owned()));
    }
    (
        file.get("type").and_then(Value::as_str).map(str::to_owned),
        file.get("path").and_then(Value::as_str).map(str::to_owned),
    )
}

fn resolve_path(base: &Path, path: &str) -> PathBuf {
    let normalized = if cfg!(windows) {
        path.to_owned()
    } else {
        path.replace('\\', "/")
    };
    let path = PathBuf::from(normalized);
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

fn reference_path_range_for_path(text: &str, base: &Path, path: &Path) -> TextRange {
    let path = path.strip_prefix(base).unwrap_or(path).to_string_lossy();
    string_value_range(text, &path)
}

fn xci_part_range(text: &str, part: &str) -> TextRange {
    let quoted = format!("\"{part}\"");
    if let Some(start) = text.find(&quoted) {
        return TextRange::new(
            TextSize::from((start + 1) as u32),
            TextSize::from((start + 1 + part.len()) as u32),
        );
    }
    if let Some(start) = text.find(part) {
        return TextRange::new(
            TextSize::from(start as u32),
            TextSize::from((start + part.len()) as u32),
        );
    }
    TextRange::empty(TextSize::from(0))
}

fn same_part(board_part: &str, core_part: &str) -> bool {
    let normalize = |part: &str| {
        part.chars()
            .filter(|character| character.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    normalize(board_part) == normalize(core_part)
}

fn project_candidates(path: &Path) -> Vec<PathBuf> {
    let Some(parent) = path.parent() else {
        return vec![path.to_owned()];
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return vec![path.to_owned()];
    };
    let mut candidates = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|candidate| {
            candidate
                .extension()
                .and_then(|extension| extension.to_str())
                == Some("alp")
        })
        .collect::<Vec<_>>();
    candidates.sort();
    candidates
}

fn string_value_range(text: &str, value: &str) -> TextRange {
    let quoted = format!("\"{value}\"");
    text.find(&quoted)
        .map(|start| {
            TextRange::new(
                TextSize::from((start + 1) as u32),
                TextSize::from((start + 1 + value.len()) as u32),
            )
        })
        .unwrap_or_else(|| TextRange::empty(TextSize::from(0)))
}

fn reference_path_range(text: &str, reference: &Value) -> TextRange {
    let (_, path) = file_reference(reference);
    path.as_deref()
        .map(|path| string_value_range(text, path))
        .unwrap_or_else(|| TextRange::empty(TextSize::from(0)))
}

fn key_value_range(text: &str, key: &str) -> TextRange {
    let key = format!("\"{key}\"");
    text.find(&key)
        .map(|start| {
            TextRange::new(
                TextSize::from(start as u32),
                TextSize::from((start + key.len()) as u32),
            )
        })
        .unwrap_or_else(|| TextRange::empty(TextSize::from(0)))
}

fn json_error_range(text: &str, error: &serde_json::Error) -> TextRange {
    if error.is_eof() {
        return TextRange::empty(TextSize::from(text.len() as u32));
    }
    let line_start = text
        .split_inclusive('\n')
        .take(error.line().saturating_sub(1))
        .map(str::len)
        .sum::<usize>();
    let line = text[line_start..]
        .split(['\n', '\r'])
        .next()
        .unwrap_or_default();
    let offset = line_start + error.column().saturating_sub(1).min(line.len());
    let offset = offset.min(text.len());
    TextRange::empty(TextSize::from(offset as u32))
}

fn version_error_range(text: &str, error: &ProjectVersionError) -> TextRange {
    match error {
        ProjectVersionError::Missing => key_value_range(text, "project"),
        ProjectVersionError::NotAString => key_value_range(text, "type"),
        ProjectVersionError::InvalidFormat(raw) => string_value_range(text, raw),
        ProjectVersionError::TooNew(version) | ProjectVersionError::Unsupported(version) => {
            string_value_range(text, &version.to_string())
        }
    }
}

fn project_diagnostic(
    severity: Severity,
    code: &'static str,
    message: impl Into<String>,
    file: FileId,
    range: TextRange,
) -> Diagnostic {
    Diagnostic {
        severity,
        code,
        message: message.into(),
        file,
        range,
        labels: Vec::new(),
        notes: Vec::new(),
        origin: Origin::Project,
    }
}

fn is_valid_sv_define_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$')
}

fn push_alp_define(defines: &mut Vec<(String, String)>, name: &str, value: String) {
    let name = name.trim();
    if is_valid_sv_define_name(name) && !value.contains(['\n', '\r']) {
        defines.push((name.to_owned(), value));
    }
}

fn parse_alp_defines(value: Option<&Value>) -> Vec<(String, String)> {
    let mut defines = Vec::new();
    match value {
        Some(Value::Object(map)) => {
            for (name, val) in map {
                match val {
                    Value::String(text) => push_alp_define(&mut defines, name, text.clone()),
                    Value::Number(num) => push_alp_define(&mut defines, name, num.to_string()),
                    Value::Bool(true) => push_alp_define(&mut defines, name, "1".to_owned()),
                    Value::Bool(false) => {}
                    Value::Null => push_alp_define(&mut defines, name, String::new()),
                    _ => {}
                }
            }
            defines.sort_by(|left, right| left.0.cmp(&right.0));
        }
        Some(Value::Array(items)) => {
            for item in items {
                let Some(raw) = item.as_str() else {
                    continue;
                };
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some((name, val)) = trimmed.split_once('=') {
                    push_alp_define(&mut defines, name, val.trim().to_owned());
                } else {
                    push_alp_define(&mut defines, trimmed, String::new());
                }
            }
        }
        _ => {}
    }
    defines
}

fn parse_alp_include_dirs(value: Option<&Value>, base: &Path) -> Vec<PathBuf> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for item in items {
        let Some(raw) = item.as_str() else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resolved = resolve_path(base, trimmed);
        if !dirs.contains(&resolved) {
            dirs.push(resolved);
        }
    }
    dirs
}
