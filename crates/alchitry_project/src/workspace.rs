use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Error, ErrorKind},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

use alchitry_boards::Board;
use alchitry_constraints::{ConstraintFormat, TopPorts, default_board_bitstream_xdc};
use alchitry_diagnostics::{Diagnostic, FileId};
use alchitry_library::{Component, ComponentLibrary};
use lucid_analysis::value::{Bit, BitList, Value, Width};
use lucid_analysis::{
    AnalysisDatabase, Direction, ExternalModule, ModuleInterface, ModuleRef, ParamInfo, PortInfo,
    Project, SourceFile, TopInterface, parse_file, project_index, top_interface,
};
use lucid_syntax::format::format as format_lucid;
use salsa::Setter as _;
use sv_adapter::{
    SvAnalysis, SvDirection, SvModule, SvOptions, SvSource, SvSymbolKey, SvType, analyze,
};
use text_size::{TextRange, TextSize};

use crate::alp::ProjectInfo;
use crate::symbols::{self, SymbolOccurrence};
use crate::{
    diagnostics::ConstraintCache,
    python::{PythonChecker, PythonSource},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Lucid,
    SystemVerilog,
    SystemVerilogHeader,
    Python,
    Acf,
    NativeConstraint(ConstraintFormat),
    Alp,
    Xci,
}

impl Language {
    pub const fn is_constraint(self) -> bool {
        matches!(self, Self::Acf | Self::NativeConstraint(_))
    }

    pub const fn native_constraint_format(self) -> Option<ConstraintFormat> {
        match self {
            Self::NativeConstraint(format) => Some(format),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileRole {
    Source,
    Test,
    Extern,
    Library,
    IpStub,
    IpCore,
    Primitive,
}

#[derive(Clone)]
pub struct WorkspaceFile {
    pub id: FileId,
    pub path: PathBuf,
    pub text: String,
    pub language: Language,
    pub role: FileRole,
    pub(crate) source: SourceFile,
}

#[derive(Clone)]
pub struct BuildInputs {
    pub board: Option<Board>,
    pub top: Option<String>,
    pub source_files: Vec<WorkspaceFile>,
    pub constraint_files: Vec<WorkspaceFile>,
    pub ip_cores: Vec<IpCoreInfo>,
}

use crate::alp::IpCoreInfo;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimInterface {
    pub interface: ModuleInterface,
    pub structs: Vec<lucid_analysis::value::StructType>,
    pub sv_module: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SvInputSnapshot {
    sources: Vec<(FileId, PathBuf, String)>,
    headers: Vec<(FileId, PathBuf, String)>,
    testbench_files: Vec<FileId>,
    lint: bool,
}

pub struct Workspace {
    pub(crate) db: AnalysisDatabase,
    pub(crate) project: Project,
    pub(crate) files: BTreeMap<PathBuf, WorkspaceFile>,
    external_modules: HashMap<String, ExternalModule>,
    next_file_id: u32,
    cached_sv_snapshot: Option<SvInputSnapshot>,
    pub(crate) cached_sv_analysis: SvAnalysis,
    pub(crate) cached_symbols: Option<Vec<SymbolOccurrence>>,
    cached_acf_parses: HashMap<FileId, acf_syntax::Parse>,
    lint: bool,
    pub(crate) board: Option<Board>,
    pub(crate) bitstream_xdc: Option<String>,
    pub(crate) project_default_top: Option<String>,
    pub(crate) top_override: Option<String>,
    pub(crate) project_info: Option<ProjectInfo>,
    pub(crate) project_load_diagnostics: Vec<Diagnostic>,
    pub(crate) component_library: ComponentLibrary,
    pub(crate) constraint_cache: Option<ConstraintCache>,
    python_checker: Option<Box<dyn PythonChecker>>,
    cached_python_key: Option<Vec<(FileId, PathBuf, String)>>,
    cached_python_diagnostics: Vec<Diagnostic>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

impl Workspace {
    pub fn new() -> Self {
        let db = AnalysisDatabase::default();
        let project = Project::new(&db, Vec::new(), Vec::new(), Vec::new(), None);
        let mut workspace = Self {
            db,
            project,
            files: BTreeMap::new(),
            external_modules: HashMap::new(),
            next_file_id: 0,
            cached_sv_snapshot: None,
            cached_sv_analysis: SvAnalysis::default(),
            cached_symbols: None,
            cached_acf_parses: HashMap::new(),
            lint: true,
            board: None,
            bitstream_xdc: None,
            project_default_top: None,
            top_override: None,
            project_info: None,
            project_load_diagnostics: Vec::new(),
            component_library: ComponentLibrary::default(),
            constraint_cache: None,
            python_checker: None,
            cached_python_key: None,
            cached_python_diagnostics: Vec::new(),
        };
        workspace.sync_primitive_stubs();
        workspace
    }

    pub fn upsert_file(
        &mut self,
        path: impl Into<PathBuf>,
        text: impl Into<String>,
        role: FileRole,
    ) -> Result<FileId, Error> {
        let path = path.into();
        let text = text.into();
        let language = language_for_path(&path)?;
        if let Some(file) = self.files.get_mut(&path) {
            let text_or_language_changed = file.text != text || file.language != language;
            let symbols_changed = text_or_language_changed || file.role != role;
            if file.text != text {
                file.source.set_text(&mut self.db).to(text.clone());
                file.text = text;
            }
            file.language = language;
            file.role = role;
            if text_or_language_changed {
                self.cached_acf_parses.remove(&file.id);
            }
            if symbols_changed {
                self.cached_symbols = None;
                self.constraint_cache = None;
            }
            return Ok(file.id);
        }

        let id = FileId(self.next_file_id);
        self.next_file_id = self
            .next_file_id
            .checked_add(1)
            .ok_or_else(|| Error::other("workspace has exhausted its file IDs"))?;
        let source = SourceFile::new(&self.db, id, path.clone(), text.clone());
        self.files.insert(
            path.clone(),
            WorkspaceFile {
                id,
                path,
                text,
                language,
                role,
                source,
            },
        );
        self.cached_symbols = None;
        self.constraint_cache = None;
        Ok(id)
    }

    pub fn remove_file(&mut self, path: impl AsRef<Path>) -> Option<FileId> {
        let removed = self.files.remove(path.as_ref()).map(|file| file.id);
        if let Some(id) = removed {
            self.cached_acf_parses.remove(&id);
            self.cached_symbols = None;
            self.constraint_cache = None;
        }
        removed
    }

    pub(crate) fn acf_parse(&mut self, file: FileId) -> Option<acf_syntax::Parse> {
        let source = self.file(file)?;
        if source.language != Language::Acf {
            return None;
        }
        if let Some(parsed) = self.cached_acf_parses.get(&file) {
            return Some(parsed.clone());
        }
        let parsed = acf_syntax::parse(&source.text);
        self.cached_acf_parses.insert(file, parsed.clone());
        Some(parsed)
    }

    pub fn set_top(&mut self, top: Option<String>) {
        self.top_override = top;
        self.apply_effective_top();
    }

    pub fn set_board(&mut self, board: Option<Board>) {
        self.board = board;
        self.sync_primitive_stubs();
        if let Some(info) = self.project_info.as_mut() {
            info.board = board;
        }
        self.constraint_cache = None;
    }

    pub fn board(&self) -> Option<Board> {
        self.board
    }

    pub fn bitstream_xdc(&self) -> Option<&str> {
        self.bitstream_xdc.as_deref()
    }

    pub fn set_bitstream_xdc(&mut self, xdc: Option<String>) {
        self.bitstream_xdc = xdc.clone();
        if let Some(info) = self.project_info.as_mut() {
            info.bitstream_xdc = xdc;
        }
    }

    pub fn effective_bitstream_xdc(&self) -> Option<String> {
        let board = self.board?;
        Some(
            self.bitstream_xdc
                .clone()
                .unwrap_or_else(|| default_board_bitstream_xdc(board)),
        )
    }

    pub fn sv_module_names(&mut self, file: FileId) -> Vec<String> {
        self.refresh_sv_analysis();
        self.cached_sv_analysis
            .modules
            .iter()
            .filter(|module| module.file == file)
            .map(|module| module.name.clone())
            .collect()
    }

    pub fn top_interface(&mut self) -> Option<TopInterface> {
        self.refresh_sv_analysis();
        self.effective_top()?;
        top_interface(&self.db, self.project)
    }

    pub fn top_inout_ports(&mut self) -> Vec<String> {
        self.refresh_sv_analysis();
        let externals = self.sync_external_modules();
        self.sync_lucid_project_inputs(externals);
        let Some(top) = self.effective_top() else {
            return Vec::new();
        };
        let index = project_index(&self.db, self.project);
        let Some((_, module)) = index.modules.iter().find(|(name, _)| name == top) else {
            return Vec::new();
        };
        match module {
            ModuleRef::Lucid(module_id) => {
                let source = module_id.file(&self.db);
                let parsed = parse_file(&self.db, source);
                parsed
                    .tree()
                    .items()
                    .into_iter()
                    .find_map(|item| match item {
                        lucid_syntax::ast::Item::Module(module)
                            if module.name().is_some_and(|name| name.text() == top) =>
                        {
                            Some(module)
                        }
                        _ => None,
                    })
                    .and_then(|module| module.port_list())
                    .map(|ports| {
                        ports
                            .ports()
                            .filter_map(|port| {
                                let name = port.name()?.text();
                                let direction = port.direction()?.token()?;
                                (direction.kind() == lucid_syntax::SyntaxKind::INOUT_KW)
                                    .then_some(name)
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            }
            ModuleRef::External(external) => external
                .interface(&self.db)
                .ports
                .iter()
                .filter(|port| port.direction == Direction::InOut)
                .map(|port| port.name.clone())
                .collect(),
        }
    }

    pub fn project_info(&self) -> Option<&ProjectInfo> {
        self.project_info.as_ref()
    }

    pub fn component_library(&self) -> &ComponentLibrary {
        &self.component_library
    }

    pub fn component_source(&self, path: &str) -> Option<Component> {
        self.component_library.find(path)
    }

    pub fn set_lint_enabled(&mut self, enabled: bool) {
        self.lint = enabled;
    }

    pub fn set_python_checker(&mut self, checker: impl PythonChecker + 'static) {
        self.python_checker = Some(Box::new(checker));
        self.cached_python_key = None;
        self.cached_python_diagnostics.clear();
    }

    pub(crate) fn python_diagnostics(&mut self) -> Vec<Diagnostic> {
        let files = self.python_sources();
        let key = files
            .iter()
            .map(|file| (file.id, file.path.clone(), file.text.clone()))
            .collect::<Vec<_>>();

        let mut diagnostics = crate::python::check_static(self, &files);
        if self.cached_python_key.as_ref() != Some(&key) {
            if let Some(checker) = self.python_checker.as_mut() {
                self.cached_python_diagnostics = checker.check(&files);
                self.cached_python_key = checker.cache_results().then_some(key);
            } else {
                self.cached_python_diagnostics.clear();
                self.cached_python_key = Some(key);
            }
        }
        diagnostics.extend(self.cached_python_diagnostics.iter().cloned());
        diagnostics
    }

    pub(crate) fn python_checker_completions(
        &mut self,
        file: FileId,
        offset: TextSize,
    ) -> Vec<crate::python::PythonCompletion> {
        let files = self.python_sources();
        self.python_checker
            .as_mut()
            .map(|checker| checker.completions(&files, file, offset))
            .unwrap_or_default()
    }

    fn python_sources(&self) -> Vec<PythonSource> {
        self.files
            .values()
            .filter(|file| file.language == Language::Python)
            .map(|file| PythonSource {
                id: file.id,
                path: file.path.clone(),
                text: file.text.clone(),
                role: file.role,
            })
            .collect()
    }

    pub fn file(&self, id: FileId) -> Option<&WorkspaceFile> {
        self.files.values().find(|file| file.id == id)
    }

    pub fn files(&self) -> impl Iterator<Item = &WorkspaceFile> {
        self.files.values()
    }

    pub fn build_inputs(&self) -> BuildInputs {
        let source_files = self
            .files
            .values()
            .filter(|file| {
                matches!(file.role, FileRole::Source | FileRole::Library)
                    && matches!(
                        file.language,
                        Language::Lucid | Language::SystemVerilog | Language::SystemVerilogHeader
                    )
            })
            .cloned()
            .collect();
        let constraint_files = self
            .files
            .values()
            .filter(|file| matches!(file.language, Language::Acf | Language::NativeConstraint(_)))
            .cloned()
            .collect();
        BuildInputs {
            board: self.board,
            top: self.effective_top().map(str::to_owned),
            source_files,
            constraint_files,
            ip_cores: self
                .project_info
                .as_ref()
                .map(|info| info.ip_cores.clone())
                .unwrap_or_default(),
        }
    }

    pub fn translate(&self) -> lucid_sv::Translation {
        lucid_sv::translate(&self.db, self.project)
    }

    pub fn translate_with(&self, options: &lucid_sv::TranslateOptions) -> lucid_sv::Translation {
        lucid_sv::translate_with(&self.db, self.project, options)
    }

    pub fn test_files(&self) -> Vec<WorkspaceFile> {
        self.files
            .values()
            .filter(|file| file.role == FileRole::Test)
            .cloned()
            .collect()
    }

    pub fn instantiated_modules(&mut self) -> Vec<(String, FileId, TextRange)> {
        self.refresh_sv_analysis();
        let mut instances = Vec::new();
        for file in self.files.values() {
            if file.role == FileRole::Primitive {
                continue;
            }
            match file.language {
                Language::Lucid => {
                    let parsed = parse_file(&self.db, file.source);
                    for instance in parsed
                        .syntax_node()
                        .descendants()
                        .filter_map(lucid_syntax::ast::ModuleInst::cast)
                    {
                        if let Some(name) = instance.module_name() {
                            instances.push((name.text(), file.id, name.syntax().text_range()));
                        }
                    }
                }
                Language::SystemVerilog | Language::SystemVerilogHeader => {
                    for occurrence in self
                        .cached_sv_analysis
                        .occurrences
                        .iter()
                        .filter(|occurrence| occurrence.file == file.id && !occurrence.decl)
                    {
                        if let sv_adapter::SvSymbolKey::Module(name) = &occurrence.key {
                            instances.push((name.clone(), file.id, occurrence.range));
                        }
                    }
                }
                Language::Python
                | Language::Acf
                | Language::NativeConstraint(_)
                | Language::Alp
                | Language::Xci => {}
            }
        }
        instances.sort_by(|left, right| {
            (&left.0, left.1, left.2.start()).cmp(&(&right.0, right.1, right.2.start()))
        });
        instances.dedup();
        instances
    }

    pub fn sim_target(
        &mut self,
        module: &str,
        overrides: &[(String, Value)],
    ) -> Result<SimInterface, Vec<String>> {
        self.refresh_sv_analysis();
        let externals = self.sync_external_modules();
        self.sync_lucid_project_inputs(externals);
        let (interface, structs) =
            lucid_analysis::target_interface(&self.db, self.project, module, overrides)?;
        Ok(SimInterface {
            sv_module: module.to_owned(),
            interface,
            structs,
        })
    }

    pub fn top_ports(&mut self) -> Option<TopPorts> {
        self.refresh_sv_analysis();
        let externals = self.sync_external_modules();
        self.sync_lucid_project_inputs(externals);
        self.effective_top()?;
        let interface = top_interface(&self.db, self.project)?;
        Some(self.constraint_top_ports(&interface))
    }

    pub(crate) fn refresh_sv_analysis(&mut self) {
        let sources = self.sv_sources(Language::SystemVerilog);
        let headers = self.sv_sources(Language::SystemVerilogHeader);
        let mut testbench_list: Vec<FileId> = self
            .files
            .values()
            .filter(|file| file.role == FileRole::Test)
            .map(|file| file.id)
            .collect();
        testbench_list.sort();
        let snapshot = SvInputSnapshot {
            sources: snapshot_sources(&sources),
            headers: snapshot_sources(&headers),
            testbench_files: testbench_list.clone(),
            lint: self.lint,
        };
        if self.cached_sv_snapshot.as_ref() != Some(&snapshot) {
            let testbench_ids: HashSet<FileId> = testbench_list.into_iter().collect();
            let primitive_ids: HashSet<FileId> = self
                .files
                .values()
                .filter(|file| file.role == FileRole::Primitive)
                .map(|file| file.id)
                .collect();
            let (primitive_sources, user_sources): (Vec<_>, Vec<_>) = sources
                .iter()
                .cloned()
                .partition(|source| primitive_ids.contains(&source.file));
            self.cached_sv_analysis = if primitive_sources.is_empty() {
                analyze(
                    &sources,
                    &headers,
                    &SvOptions {
                        lint: self.lint,
                        testbench_files: testbench_ids,
                        ..SvOptions::default()
                    },
                )
            } else if user_sources.is_empty() && headers.is_empty() {
                cached_primitive_sv_analysis(&primitive_sources)
            } else {
                let primitive_analysis = cached_primitive_sv_analysis(&primitive_sources);
                let mut user_analysis = analyze(
                    &user_sources,
                    &headers,
                    &SvOptions {
                        lint: self.lint,
                        testbench_files: testbench_ids.clone(),
                        ..SvOptions::default()
                    },
                );
                let primitive_names: HashSet<&str> = primitive_analysis
                    .modules
                    .iter()
                    .map(|module| module.name.as_str())
                    .collect();
                let references_primitive = user_analysis.occurrences.iter().any(|occurrence| {
                    matches!(
                        &occurrence.key,
                        SvSymbolKey::Module(name) if primitive_names.contains(name.as_str())
                    )
                });
                if references_primitive {
                    analyze(
                        &sources,
                        &headers,
                        &SvOptions {
                            lint: self.lint,
                            known_modules: Vec::new(),
                            skip_diagnostics_files: primitive_ids,
                            testbench_files: testbench_ids,
                        },
                    )
                } else {
                    user_analysis.modules.extend(primitive_analysis.modules);
                    user_analysis
                        .occurrences
                        .extend(primitive_analysis.occurrences);
                    user_analysis
                }
            };
            self.cached_sv_snapshot = Some(snapshot);
        }
    }

    pub(crate) fn apply_effective_top(&mut self) {
        let top = self.effective_top().map(str::to_owned);
        if self.project.top(&self.db) != &top {
            self.project.set_top(&mut self.db).to(top.clone());
        }
        let top_file = top
            .as_deref()
            .and_then(|name| self.find_module_by_name(name).map(|(file, _)| file));
        if let Some(info) = self.project_info.as_mut() {
            info.top = top;
            info.top_file = top_file;
        }
        self.cached_symbols = None;
        self.constraint_cache = None;
    }

    pub fn top(&self) -> Option<&str> {
        self.effective_top()
    }

    pub(crate) fn effective_top(&self) -> Option<&str> {
        self.top_override
            .as_deref()
            .or(self.project_default_top.as_deref())
    }

    pub fn symbol_occurrences(&mut self) -> Vec<SymbolOccurrence> {
        let _ = self.diagnostics();
        if self.cached_symbols.is_none() {
            self.cached_symbols = Some(symbols::collect(self));
        }
        self.cached_symbols.clone().unwrap_or_default()
    }

    pub fn occurrence_at(&mut self, file: FileId, offset: TextSize) -> Option<SymbolOccurrence> {
        self.symbol_occurrences()
            .into_iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))
    }

    pub fn references(&mut self, file: FileId, offset: TextSize) -> Vec<SymbolOccurrence> {
        let occurrences = self.symbol_occurrences();
        let Some(target) = occurrences
            .iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))
        else {
            return Vec::new();
        };
        let key = target.key.clone();
        occurrences
            .into_iter()
            .filter(|occurrence| occurrence.key == key)
            .collect()
    }

    pub fn definition(&mut self, file: FileId, offset: TextSize) -> Option<SymbolOccurrence> {
        let occurrences = self.symbol_occurrences();
        let key = occurrences
            .iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))?
            .key
            .clone();
        occurrences
            .into_iter()
            .find(|occurrence| occurrence.key == key && occurrence.decl)
    }

    pub fn rename(
        &mut self,
        file: FileId,
        offset: TextSize,
        new_name: &str,
    ) -> Result<Vec<(FileId, TextRange, String)>, String> {
        let occurrences = self.symbol_occurrences();
        let Some(target) = occurrences
            .iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))
        else {
            return Err("no renameable symbol at this position".to_owned());
        };
        let key = target.key.clone();
        let occurrences: Vec<_> = occurrences
            .into_iter()
            .filter(|occurrence| occurrence.key == key)
            .collect();
        if !occurrences.iter().any(|occurrence| occurrence.decl) {
            return Err("symbol declaration is outside the workspace".to_owned());
        }
        if occurrences.iter().any(|occurrence| {
            self.file(occurrence.file).is_some_and(|file| {
                matches!(
                    file.role,
                    FileRole::Library | FileRole::IpStub | FileRole::IpCore
                )
            })
        }) {
            return Err("symbol is used by a read-only component or IP core file".to_owned());
        }
        if occurrences
            .iter()
            .any(|occurrence| !symbols::valid_identifier(occurrence.language, new_name))
        {
            return Err(format!(
                "`{new_name}` is not a valid identifier in every affected language"
            ));
        }
        let mut seen = HashSet::new();
        Ok(occurrences
            .into_iter()
            .filter(|occurrence| seen.insert((occurrence.file, occurrence.range)))
            .map(|occurrence| (occurrence.file, occurrence.range, new_name.to_owned()))
            .collect())
    }

    pub fn format(&self, file: FileId) -> Result<String, String> {
        let source = self
            .file(file)
            .ok_or_else(|| "file is not in this workspace".to_owned())?;
        match source.language {
            Language::Lucid => Ok(format_lucid(&source.text)),
            Language::SystemVerilog | Language::SystemVerilogHeader => {
                sv_adapter::format(&source.path, &source.text)
            }
            Language::Acf => Ok(acf_syntax::format::format(&source.text)),
            Language::Python => {
                Err("Python test files do not have a workspace formatter".to_owned())
            }
            Language::NativeConstraint(format) => Err(format!(
                "no formatter is available for {} constraints",
                format.name()
            )),
            Language::Alp => Err("Alchitry project files are read-only JSON".to_owned()),
            Language::Xci => Err("Vivado IP core files are read-only".to_owned()),
        }
    }

    fn sv_sources(&self, language: Language) -> Vec<SvSource> {
        self.files
            .values()
            .filter(|file| file.language == language)
            .map(|file| SvSource {
                file: file.id,
                path: file.path.clone(),
                text: file.text.clone(),
            })
            .collect()
    }

    pub(crate) fn sync_primitive_stubs(&mut self) {
        let family = self.board.map(Board::family);
        let stubs = self.component_library.primitive_stubs(family);
        let desired_paths: HashSet<_> = stubs
            .iter()
            .map(|component| PathBuf::from(&component.path))
            .collect();
        let obsolete: Vec<_> = self
            .files
            .values()
            .filter(|file| file.role == FileRole::Primitive && !desired_paths.contains(&file.path))
            .map(|file| file.path.clone())
            .collect();
        for path in obsolete {
            self.remove_file(path);
        }
        for stub in stubs {
            self.upsert_file(stub.path, stub.text, FileRole::Primitive)
                .expect("embedded primitive stubs use supported source extensions");
        }
    }

    pub(crate) fn sync_external_modules(&mut self) -> Vec<ExternalModule> {
        let mut modules = self.cached_sv_analysis.modules.clone();
        modules.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.file.cmp(&right.file))
                .then_with(|| left.name_range.start().cmp(&right.name_range.start()))
        });
        let mut seen = HashSet::new();
        modules
            .into_iter()
            .filter(|module| seen.insert(module.name.clone()))
            .map(|module| {
                let interface = module_interface(&module);
                let location = Some((module.file, module.name_range));
                let external = if let Some(external) = self.external_modules.get(&module.name) {
                    *external
                } else {
                    let external = ExternalModule::new(&self.db, interface.clone(), location);
                    self.external_modules.insert(module.name.clone(), external);
                    external
                };
                if external.interface(&self.db) != &interface {
                    external.set_interface(&mut self.db).to(interface);
                }
                if external.location(&self.db) != location {
                    external.set_location(&mut self.db).to(location);
                }
                external
            })
            .collect()
    }

    pub(crate) fn sync_lucid_project_inputs(&mut self, externals: Vec<ExternalModule>) {
        let mut files = Vec::new();
        let mut extern_files = Vec::new();
        for file in self
            .files
            .values()
            .filter(|file| file.language == Language::Lucid)
        {
            match file.role {
                FileRole::Source | FileRole::Library => files.push(file.source),
                FileRole::Test | FileRole::IpCore => {}
                FileRole::Extern | FileRole::IpStub | FileRole::Primitive => {
                    extern_files.push(file.source)
                }
            }
        }
        if self.project.files(&self.db).as_slice() != files.as_slice() {
            self.project.set_files(&mut self.db).to(files);
        }
        if self.project.extern_files(&self.db).as_slice() != extern_files.as_slice() {
            self.project.set_extern_files(&mut self.db).to(extern_files);
        }
        if self.project.externals(&self.db).as_slice() != externals.as_slice() {
            self.project.set_externals(&mut self.db).to(externals);
        }
    }
}

fn language_for_path(path: &Path) -> Result<Language, Error> {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "luc" => Ok(Language::Lucid),
        "sv" | "v" => Ok(Language::SystemVerilog),
        "svh" | "vh" => Ok(Language::SystemVerilogHeader),
        "acf" => Ok(Language::Acf),
        "xdc" => Ok(Language::NativeConstraint(ConstraintFormat::Xdc)),
        "pcf" => Ok(Language::NativeConstraint(ConstraintFormat::Pcf)),
        "sdc" => Ok(Language::NativeConstraint(ConstraintFormat::Sdc)),
        "alp" => Ok(Language::Alp),
        "xci" => Ok(Language::Xci),
        "py" => Ok(Language::Python),
        _ => Err(Error::new(
            ErrorKind::InvalidInput,
            format!("unsupported source file extension: {}", path.display()),
        )),
    }
}

fn snapshot_sources(sources: &[SvSource]) -> Vec<(FileId, PathBuf, String)> {
    sources
        .iter()
        .map(|source| (source.file, source.path.clone(), source.text.clone()))
        .collect()
}

fn module_interface(module: &SvModule) -> ModuleInterface {
    ModuleInterface {
        name: module.name.clone(),
        params: module
            .params
            .iter()
            .filter(|parameter| !parameter.local)
            .map(|parameter| ParamInfo {
                name: parameter.name.clone(),
                default: parameter.default.as_ref().map(|value| {
                    Value::Bits(BitList::new(
                        value
                            .bits
                            .iter()
                            .map(|bit| if *bit { Bit::B1 } else { Bit::B0 })
                            .collect(),
                        value.signed,
                    ))
                }),
                has_constraint: false,
            })
            .collect(),
        ports: module
            .ports
            .iter()
            .map(|port| PortInfo {
                name: port.name.clone(),
                direction: match port.direction {
                    SvDirection::Input => Direction::Input,
                    SvDirection::Output => Direction::Output,
                    SvDirection::InOut => Direction::InOut,
                },
                signed: port.signed,
                width: if port.param_dependent {
                    unknown_width(&port.ty)
                } else {
                    concrete_width(&port.ty)
                },
                sv_dims: port.param_dependent.then(|| port.dims.clone()),
            })
            .collect(),
    }
}

fn concrete_width(ty: &SvType) -> Width {
    match ty {
        SvType::Bits(width) => Width::Bits(*width),
        SvType::Array(size, element) => Width::Array(*size, Box::new(concrete_width(element))),
        SvType::Unknown => Width::Unknown,
    }
}

fn unknown_width(ty: &SvType) -> Width {
    match ty {
        SvType::Bits(_) | SvType::Unknown => Width::UnknownBits,
        SvType::Array(_, element) => Width::UnknownArray(Box::new(concrete_width(element))),
    }
}

fn cached_primitive_sv_analysis(primitive_sources: &[SvSource]) -> SvAnalysis {
    type PrimitiveSvCache = HashMap<Vec<(PathBuf, String)>, SvAnalysis>;
    static CACHE: LazyLock<Mutex<PrimitiveSvCache>> = LazyLock::new(|| Mutex::new(HashMap::new()));

    let mut sorted: Vec<&SvSource> = primitive_sources.iter().collect();
    sorted.sort_by(|left, right| left.path.cmp(&right.path));
    let key: Vec<(PathBuf, String)> = sorted
        .iter()
        .map(|source| (source.path.clone(), source.text.clone()))
        .collect();

    let cached = {
        let guard = CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(&key).cloned()
    };
    let mut analysis = match cached {
        Some(analysis) => analysis,
        None => {
            let canonical_sources: Vec<SvSource> = sorted
                .iter()
                .enumerate()
                .map(|(index, source)| SvSource {
                    file: FileId(index as u32),
                    path: source.path.clone(),
                    text: source.text.clone(),
                })
                .collect();
            let skip_ids: HashSet<FileId> =
                canonical_sources.iter().map(|source| source.file).collect();
            let computed = analyze(
                &canonical_sources,
                &[],
                &SvOptions {
                    lint: false,
                    known_modules: Vec::new(),
                    skip_diagnostics_files: skip_ids,
                    testbench_files: HashSet::new(),
                },
            );
            let mut guard = CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.entry(key).or_insert_with(|| computed.clone()).clone()
        }
    };

    let remap = |file: FileId| -> FileId {
        sorted
            .get(file.0 as usize)
            .map_or(file, |source| source.file)
    };
    for module in &mut analysis.modules {
        module.file = remap(module.file);
    }
    for occurrence in &mut analysis.occurrences {
        occurrence.file = remap(occurrence.file);
        if let SvSymbolKey::Local(file, _) = &mut occurrence.key {
            *file = remap(*file);
        }
    }
    analysis
}

#[cfg(test)]
mod tests {
    use super::{FileRole, Language, Workspace};

    #[test]
    fn classifies_lucid_systemverilog_and_header_paths() {
        let mut workspace = Workspace::new();
        let lucid = workspace
            .upsert_file(
                "src/top.luc",
                "module top () {}".to_owned(),
                FileRole::Source,
            )
            .unwrap();
        let sv = workspace
            .upsert_file(
                "rtl/top.sv",
                "module top; endmodule".to_owned(),
                FileRole::Source,
            )
            .unwrap();
        let header = workspace
            .upsert_file(
                "rtl/defs.svh",
                "`define WIDTH 8".to_owned(),
                FileRole::Extern,
            )
            .unwrap();

        assert_eq!(workspace.file(lucid).unwrap().language, Language::Lucid);
        assert_eq!(
            workspace.file(sv).unwrap().language,
            Language::SystemVerilog
        );
        assert_eq!(
            workspace.file(header).unwrap().language,
            Language::SystemVerilogHeader
        );
    }

    #[test]
    fn caches_acf_parses_and_invalidates_on_edit_or_remove() {
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("pins.acf", "pin clk C11;\n".to_owned(), FileRole::Source)
            .unwrap();

        let first = workspace.acf_parse(file).expect("first acf parse");
        assert!(workspace.cached_acf_parses.contains_key(&file));
        let second = workspace.acf_parse(file).expect("cached acf parse");
        assert_eq!(first, second);

        workspace
            .upsert_file("pins.acf", "pin clk D12;\n".to_owned(), FileRole::Source)
            .unwrap();
        assert!(!workspace.cached_acf_parses.contains_key(&file));
        let updated = workspace.acf_parse(file).expect("reparsed acf");
        assert_ne!(first, updated);

        workspace.remove_file("pins.acf").unwrap();
        assert!(!workspace.cached_acf_parses.contains_key(&file));
        assert!(workspace.acf_parse(file).is_none());
    }

    #[test]
    fn caches_primitive_sv_analysis_across_workspaces_and_remaps_file_ids() {
        use super::Board;

        let mut first = Workspace::new();
        first.set_board(Some(Board::Au));
        let first_stub_id = first
            .files()
            .find(|file| file.role == FileRole::Primitive)
            .unwrap()
            .id;
        first.refresh_sv_analysis();
        assert!(!first.cached_sv_analysis.modules.is_empty());
        assert!(
            first
                .cached_sv_analysis
                .modules
                .iter()
                .all(|module| module.file == first_stub_id)
        );

        let mut second = Workspace::new();
        // Insert a Lucid file first so the primitive stub gets a different FileId.
        second
            .upsert_file(
                "source/top.luc",
                "module top () { always {} }\n",
                FileRole::Source,
            )
            .unwrap();
        second.set_board(Some(Board::Au));
        let second_stub_id = second
            .files()
            .find(|file| file.role == FileRole::Primitive)
            .unwrap()
            .id;
        second.refresh_sv_analysis();
        assert_eq!(
            second.cached_sv_analysis.modules.len(),
            first.cached_sv_analysis.modules.len()
        );
        assert!(
            second
                .cached_sv_analysis
                .modules
                .iter()
                .all(|module| module.file == second_stub_id)
        );
    }

    #[test]
    fn language_for_path_classifies_all_supported_extensions_and_rejects_unknown() {
        use std::path::Path;

        use alchitry_constraints::ConstraintFormat;

        use super::language_for_path;

        let cases = [
            ("a.luc", Language::Lucid),
            ("a.LUC", Language::Lucid),
            ("a.sv", Language::SystemVerilog),
            ("a.v", Language::SystemVerilog),
            ("a.svh", Language::SystemVerilogHeader),
            ("a.vh", Language::SystemVerilogHeader),
            ("a.acf", Language::Acf),
            ("a.xdc", Language::NativeConstraint(ConstraintFormat::Xdc)),
            ("a.pcf", Language::NativeConstraint(ConstraintFormat::Pcf)),
            ("a.sdc", Language::NativeConstraint(ConstraintFormat::Sdc)),
            ("a.alp", Language::Alp),
            ("a.xci", Language::Xci),
            ("a.py", Language::Python),
        ];
        for (path, expected) in cases {
            assert_eq!(
                language_for_path(Path::new(path)).unwrap(),
                expected,
                "{path}"
            );
        }
        assert!(language_for_path(Path::new("a.txt")).is_err());
        assert!(language_for_path(Path::new("no_extension")).is_err());
    }

    #[test]
    fn upsert_role_change_and_set_lint_enabled_invalidate_caches() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "src/top.luc",
                "module top (input clk) {}\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file("pins.acf", "pin clk C11;\n", FileRole::Source)
            .unwrap();
        workspace.set_top(Some("top".to_owned()));

        let _ = workspace.symbol_occurrences();
        assert!(workspace.cached_symbols.is_some());
        assert!(workspace.constraint_cache.is_some());

        // Same text, different role must invalidate symbol and constraint caches.
        workspace
            .upsert_file("pins.acf", "pin clk C11;\n", FileRole::Library)
            .unwrap();
        assert!(workspace.cached_symbols.is_none());
        assert!(workspace.constraint_cache.is_none());

        // Toggling set_lint_enabled invalidates SV analysis snapshot and updates diagnostics.
        let sv_file = workspace
            .upsert_file(
                "rtl/ff.sv",
                "module ff (input logic clk, input logic d);\n    logic q;\n    always_ff @(posedge clk) q = d;\nendmodule\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_lint_enabled(false);
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == sv_file && d.code == "always-ff-non-blocking"))
        );
        workspace.set_lint_enabled(true);
        assert!(
            workspace
                .diagnostics()
                .iter()
                .any(|d| d.file == sv_file && d.code == "always-ff-non-blocking")
        );
    }
}
