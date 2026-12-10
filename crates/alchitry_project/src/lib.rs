use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Error, ErrorKind},
    path::{Path, PathBuf},
};

use alchitry_boards::Board;
use alchitry_constraints::{
    ConstraintFile, ConstraintFormat, ConstraintSet, PortDirection, PortType, TopPort, TopPorts,
    check_acf, check_coverage, not_checked_diagnostic,
};
use alchitry_diagnostics::{Diagnostic, FileId, sort_and_dedup};
use alchitry_library::{Component, ComponentLibrary};
use lucid_analysis::value::{Bit, BitList, StructType, Value, Width};
use lucid_analysis::{
    AnalysisDatabase, Direction, ExternalModule, ModuleInterface, ModuleRef, ParamInfo, PortInfo,
    Project, SourceFile, TopInterface, project_diagnostics, project_index, top_interface,
};
use lucid_syntax::format::format as format_lucid;
use salsa::Setter as _;
use sv_adapter::{SvAnalysis, SvDirection, SvModule, SvOptions, SvSource, SvType, analyze};
use text_size::{TextRange, TextSize};

mod alp;
mod project_ops;
mod symbols;
mod xci;

pub use alp::{IpCoreInfo, ProjectFileInfo, ProjectInfo};
pub use project_ops::{
    NewFileKind, create_project_file, delete_project_file, register_project_file,
    rename_project_file, save_project_as,
};
pub use symbols::{SymbolKey, SymbolOccurrence};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Lucid,
    SystemVerilog,
    SystemVerilogHeader,
    Python,
    Acf,
    NativeConstraint(ConstraintFormat),
    Alp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileRole {
    Source,
    Test,
    Extern,
    Library,
    IpStub,
    Primitive,
}

#[derive(Clone)]
pub struct WorkspaceFile {
    pub id: FileId,
    pub path: PathBuf,
    pub text: String,
    pub language: Language,
    pub role: FileRole,
    source: SourceFile,
}

#[derive(Clone)]
pub struct BuildInputs {
    pub board: Option<Board>,
    pub top: Option<String>,
    pub source_files: Vec<WorkspaceFile>,
    pub constraint_files: Vec<WorkspaceFile>,
    pub ip_cores: Vec<IpCoreInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceCompletion {
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverDeclaration {
    pub line: String,
    pub language: Language,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceHover {
    pub range: TextRange,
    pub text: String,
    pub declaration: Option<HoverDeclaration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimInterface {
    pub interface: ModuleInterface,
    pub structs: Vec<StructType>,
    pub sv_module: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SvInputSnapshot {
    sources: Vec<(FileId, PathBuf, String)>,
    headers: Vec<(FileId, PathBuf, String)>,
    lint: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConstraintCacheKey {
    files: Vec<(FileId, Language, FileRole, String)>,
    board: Option<Board>,
    top: Option<String>,
    top_interface: Option<TopInterface>,
    mig_present: bool,
}

#[derive(Clone)]
struct ConstraintCache {
    key: ConstraintCacheKey,
    set: ConstraintSet,
    diagnostics: Vec<Diagnostic>,
}

pub struct Workspace {
    db: AnalysisDatabase,
    project: Project,
    files: BTreeMap<PathBuf, WorkspaceFile>,
    external_modules: HashMap<String, ExternalModule>,
    next_file_id: u32,
    cached_sv_snapshot: Option<SvInputSnapshot>,
    cached_sv_analysis: SvAnalysis,
    cached_symbols: Option<Vec<SymbolOccurrence>>,
    lint: bool,
    board: Option<Board>,
    project_default_top: Option<String>,
    top_override: Option<String>,
    project_info: Option<ProjectInfo>,
    project_load_diagnostics: Vec<Diagnostic>,
    component_library: ComponentLibrary,
    constraint_cache: Option<ConstraintCache>,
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
            lint: true,
            board: None,
            project_default_top: None,
            top_override: None,
            project_info: None,
            project_load_diagnostics: Vec::new(),
            component_library: ComponentLibrary::default(),
            constraint_cache: None,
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
            let symbols_changed =
                file.text != text || file.language != language || file.role != role;
            if file.text != text {
                file.source.set_text(&mut self.db).to(text.clone());
                file.text = text;
            }
            file.language = language;
            file.role = role;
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
        if removed.is_some() {
            self.cached_symbols = None;
            self.constraint_cache = None;
        }
        removed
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

    pub fn primitive_models(&self, modules: &[String]) -> Vec<(String, String)> {
        self.component_library
            .primitive_models(self.board.map(Board::family), modules)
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
                let parsed = lucid_syntax::parse(source.text(&self.db));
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

    pub fn diagnostics(&mut self) -> Vec<Diagnostic> {
        self.refresh_sv_analysis();

        let externals = self.sync_external_modules();
        self.sync_lucid_project_inputs(externals);
        let lucid_diagnostics = project_diagnostics(&self.db, self.project);
        let known_modules = lucid_module_names(project_index(&self.db, self.project));
        let mut diagnostics = lucid_diagnostics;
        diagnostics.extend(
            self.cached_sv_analysis
                .diagnostics
                .iter()
                .filter(|diagnostic| {
                    !self
                        .file(diagnostic.file)
                        .is_some_and(|file| file.role == FileRole::Primitive)
                        && !is_known_lucid_module_diagnostic(diagnostic, &known_modules)
                })
                .cloned(),
        );
        diagnostics.extend(self.project_load_diagnostics.iter().cloned());
        diagnostics.extend(self.ip_core_part_diagnostics());
        diagnostics.extend(self.constraint_diagnostics());
        sort_and_dedup(&mut diagnostics, |file| {
            self.file(file)
                .map(|file| file.path.as_path())
                .unwrap_or_else(|| Path::new(""))
        });
        diagnostics
    }

    pub fn constraint_set(&mut self) -> ConstraintSet {
        let _ = self.diagnostics();
        self.constraint_cache
            .as_ref()
            .map(|cache| cache.set.clone())
            .unwrap_or_default()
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
                    let parsed = lucid_syntax::parse(&file.text);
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
                | Language::Alp => {}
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

    fn refresh_sv_analysis(&mut self) {
        let sources = self.sv_sources(Language::SystemVerilog);
        let headers = self.sv_sources(Language::SystemVerilogHeader);
        let snapshot = SvInputSnapshot {
            sources: snapshot_sources(&sources),
            headers: snapshot_sources(&headers),
            lint: self.lint,
        };
        if self.cached_sv_snapshot.as_ref() != Some(&snapshot) {
            self.cached_sv_analysis = analyze(
                &sources,
                &headers,
                &SvOptions {
                    lint: self.lint,
                    known_modules: Vec::new(),
                },
            );
            self.cached_sv_snapshot = Some(snapshot);
        }
    }

    fn apply_effective_top(&mut self) {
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

    fn effective_top(&self) -> Option<&str> {
        self.top_override
            .as_deref()
            .or(self.project_default_top.as_deref())
    }

    fn constraint_diagnostics(&mut self) -> Vec<Diagnostic> {
        let constraint_files = self
            .files
            .values()
            .filter(|file| matches!(file.language, Language::Acf | Language::NativeConstraint(_)))
            .collect::<Vec<_>>();
        if constraint_files.is_empty() {
            self.constraint_cache = None;
            return Vec::new();
        }

        let top_name = self.project.top(&self.db).clone();
        let interface = top_name
            .as_ref()
            .and_then(|_| top_interface(&self.db, self.project));
        let top_ports = interface
            .as_ref()
            .map(|interface| self.constraint_top_ports(interface));
        let index = project_index(&self.db, self.project);
        let mig_present = index
            .modules
            .iter()
            .any(|(name, _)| name == "mig_7series_0")
            || self
                .project_info
                .as_ref()
                .is_some_and(|info| info.ip_cores.iter().any(|ip| ip.name == "mig_7series_0"));
        let key = ConstraintCacheKey {
            files: constraint_files
                .iter()
                .map(|file| (file.id, file.language, file.role, file.text.clone()))
                .collect(),
            board: self.board,
            top: top_name,
            top_interface: interface,
            mig_present,
        };
        if let Some(cache) = &self.constraint_cache
            && cache.key == key
        {
            return cache.diagnostics.clone();
        }

        let acf_files = constraint_files
            .iter()
            .filter(|file| file.language == Language::Acf)
            .map(|file| ConstraintFile {
                file: file.id,
                path: file.path.clone(),
                text: file.text.clone(),
                library: file.role == FileRole::Library,
            })
            .collect::<Vec<_>>();
        let (set, mut diagnostics) = check_acf(&acf_files, self.board, top_ports.as_ref());
        for file in &constraint_files {
            if let Language::NativeConstraint(format) = file.language {
                diagnostics.push(not_checked_diagnostic(
                    file.id,
                    TextRange::new(TextSize::from(0), TextSize::from(file.text.len() as u32)),
                    format,
                ));
            }
        }
        if let Some(top_ports) = &top_ports {
            diagnostics.extend(check_coverage(&set, top_ports, mig_present));
        }
        self.constraint_cache = Some(ConstraintCache {
            key,
            set,
            diagnostics: diagnostics.clone(),
        });
        diagnostics
    }

    fn constraint_top_ports(&self, interface: &TopInterface) -> TopPorts {
        let mut ranges = interface
            .port_ranges
            .iter()
            .map(|(name, file, range)| (name.clone(), (*file, *range)))
            .collect::<HashMap<_, _>>();
        for occurrence in &self.cached_sv_analysis.occurrences {
            if !occurrence.decl {
                continue;
            }
            if let sv_adapter::SvSymbolKey::Port(module, port) = &occurrence.key
                && module == &interface.interface.name
            {
                ranges.insert(port.clone(), (occurrence.file, occurrence.range));
            }
        }
        let fallback_file = self
            .project_info
            .as_ref()
            .and_then(|info| info.top_file)
            .unwrap_or(FileId(0));
        TopPorts {
            ports: interface
                .interface
                .ports
                .iter()
                .map(|port| {
                    let (file, range) = ranges
                        .get(&port.name)
                        .copied()
                        .unwrap_or((fallback_file, TextRange::empty(TextSize::from(0))));
                    TopPort {
                        name: port.name.clone(),
                        direction: match port.direction {
                            Direction::Input => PortDirection::Input,
                            Direction::Output => PortDirection::Output,
                            Direction::InOut => PortDirection::InOut,
                        },
                        width: constraint_port_type(
                            &port.width,
                            &interface.structs,
                            &mut HashSet::new(),
                        ),
                        file,
                        range,
                    }
                })
                .collect(),
        }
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

    pub fn completions(&mut self, file: FileId, offset: TextSize) -> Vec<WorkspaceCompletion> {
        let Some(source) = self.file(file).cloned() else {
            return Vec::new();
        };
        let cursor = (u32::from(offset) as usize).min(source.text.len());
        let Some(before_cursor) = source.text.get(..cursor) else {
            return Vec::new();
        };
        let start = before_cursor
            .char_indices()
            .rev()
            .take_while(|(_, character)| is_identifier_continue(*character))
            .last()
            .map(|(offset, _)| offset)
            .unwrap_or(before_cursor.len());
        let prefix = &before_cursor[start..];
        if prefix.is_empty() {
            return Vec::new();
        }

        let keywords: &[&str] = match source.language {
            Language::Lucid => &[
                "always", "case", "default", "else", "enum", "for", "global", "if", "in", "module",
                "repeat", "sig", "struct", "switch", "when",
            ],
            Language::SystemVerilog | Language::SystemVerilogHeader => &[
                "always_comb",
                "always_ff",
                "always_latch",
                "assign",
                "begin",
                "case",
                "default",
                "else",
                "end",
                "endcase",
                "endmodule",
                "function",
                "if",
                "input",
                "integer",
                "localparam",
                "logic",
                "module",
                "output",
                "parameter",
                "reg",
                "struct",
                "typedef",
                "wire",
            ],
            Language::Acf => &[],
            Language::Python | Language::NativeConstraint(_) | Language::Alp => &[],
        };
        let mut candidates = HashMap::<String, String>::new();
        for keyword in keywords
            .iter()
            .copied()
            .filter(|keyword| keyword.starts_with(prefix))
        {
            candidates.insert(keyword.to_owned(), "Keyword".to_owned());
        }
        for occurrence in self.symbol_occurrences().into_iter().filter(|occurrence| {
            occurrence.decl
                && matches!(
                    occurrence.language,
                    Language::Lucid | Language::SystemVerilog | Language::SystemVerilogHeader
                )
        }) {
            let Some(name) = symbol_key_name(&occurrence.key).or_else(|| {
                self.file(occurrence.file).and_then(|file| {
                    file.text
                        .get(
                            u32::from(occurrence.range.start()) as usize
                                ..u32::from(occurrence.range.end()) as usize,
                        )
                        .map(str::to_owned)
                })
            }) else {
                continue;
            };
            if name.starts_with(prefix) {
                let detail = match &occurrence.key {
                    SymbolKey::Module(_) => "Module",
                    SymbolKey::Port(_, _) => "Port",
                    SymbolKey::Param(_, _) => "Parameter",
                    SymbolKey::Global(namespace, _)
                    | SymbolKey::GlobalEnumVariant(namespace, _, _) => namespace.as_str(),
                    SymbolKey::LucidLocal(_, _) | SymbolKey::SvLocal(_, _) => "Local symbol",
                };
                candidates.entry(name).or_insert_with(|| detail.to_owned());
            }
        }
        let mut completions = candidates
            .into_iter()
            .map(|(label, detail)| WorkspaceCompletion { label, detail })
            .collect::<Vec<_>>();
        completions.sort_by(|left, right| left.label.cmp(&right.label));
        completions
    }

    pub fn hover(&mut self, file: FileId, offset: TextSize) -> Option<WorkspaceHover> {
        let diagnostics = self.diagnostics();
        if let Some(diagnostic) = diagnostics.iter().find(|diagnostic| {
            diagnostic.file == file
                && (diagnostic.range.contains(offset)
                    || (diagnostic.range.is_empty() && diagnostic.range.start() == offset))
        }) {
            return Some(WorkspaceHover {
                range: diagnostic.range,
                text: format!("{}: {}", diagnostic.severity.as_str(), diagnostic.message),
                declaration: None,
            });
        }
        let occurrences = self.symbol_occurrences();
        let occurrence = occurrences
            .iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))?
            .clone();
        let name = symbol_key_name(&occurrence.key).or_else(|| {
            self.file(occurrence.file).and_then(|file| {
                file.text
                    .get(
                        u32::from(occurrence.range.start()) as usize
                            ..u32::from(occurrence.range.end()) as usize,
                    )
                    .map(str::to_owned)
            })
        })?;
        let kind = match occurrence.key {
            SymbolKey::Module(_) => "module",
            SymbolKey::Port(_, _) => "port",
            SymbolKey::Param(_, _) => "parameter",
            SymbolKey::LucidLocal(_, _) | SymbolKey::SvLocal(_, _) => "local symbol",
            SymbolKey::Global(_, _) => "global symbol",
            SymbolKey::GlobalEnumVariant(_, _, _) => "enum variant",
        };
        let declaration = occurrences
            .iter()
            .find(|candidate| candidate.key == occurrence.key && candidate.decl)
            .and_then(|decl| {
                let decl_file = self.file(decl.file)?;
                let line = line_containing_offset(&decl_file.text, decl.range.start())?;
                Some(HoverDeclaration {
                    line,
                    language: decl_file.language,
                })
            });
        Some(WorkspaceHover {
            range: occurrence.range,
            text: format!("{kind} {name}"),
            declaration,
        })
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
            self.file(occurrence.file)
                .is_some_and(|file| matches!(file.role, FileRole::Library | FileRole::IpStub))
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

    fn sync_primitive_stubs(&mut self) {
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

    fn sync_external_modules(&mut self) -> Vec<ExternalModule> {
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

    fn sync_lucid_project_inputs(&mut self, externals: Vec<ExternalModule>) {
        let mut files = Vec::new();
        let mut extern_files = Vec::new();
        for file in self
            .files
            .values()
            .filter(|file| file.language == Language::Lucid)
        {
            match file.role {
                FileRole::Source | FileRole::Library => files.push(file.source),
                FileRole::Test => {}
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

fn constraint_port_type(
    width: &Width,
    structs: &[StructType],
    visiting: &mut HashSet<u32>,
) -> PortType {
    match width {
        Width::Bits(width) => PortType::Bits(*width),
        Width::Array(size, element) => PortType::Array(
            *size,
            Box::new(constraint_port_type(element, structs, visiting)),
        ),
        Width::Struct(id) => {
            if !visiting.insert(*id) {
                return PortType::Unknown;
            }
            let result = structs
                .iter()
                .find(|struct_type| struct_type.id == *id)
                .map(|struct_type| {
                    PortType::Struct(
                        struct_type
                            .members
                            .iter()
                            .map(|member| {
                                (
                                    member.name.clone(),
                                    constraint_port_type(&member.width, structs, visiting),
                                )
                            })
                            .collect(),
                    )
                })
                .unwrap_or(PortType::Unknown);
            visiting.remove(id);
            result
        }
        Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => PortType::Unknown,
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

fn lucid_module_names(index: &lucid_analysis::ProjectIndex<'_>) -> HashSet<String> {
    index
        .modules
        .iter()
        .filter(|&(_, module)| matches!(module, ModuleRef::Lucid(_)))
        .map(|(name, _)| name.clone())
        .collect()
}

fn is_known_lucid_module_diagnostic(diagnostic: &Diagnostic, names: &HashSet<String>) -> bool {
    if diagnostic.code != "unknown-definition" {
        return false;
    }
    let Some((_, name)) = diagnostic.message.split_once("called `") else {
        return false;
    };
    let name = name.split('`').next().unwrap_or_default();
    names.contains(name)
}

fn is_identifier_continue(character: char) -> bool {
    character == '_' || character == '$' || character.is_alphanumeric()
}

fn line_containing_offset(text: &str, offset: TextSize) -> Option<String> {
    let offset = (u32::from(offset) as usize).min(text.len());
    let start = text[..offset].rfind('\n').map_or(0, |index| index + 1);
    let end = text[offset..]
        .find('\n')
        .map_or(text.len(), |index| offset + index);
    let line = text[start..end].trim_end_matches('\r').trim();
    (!line.is_empty()).then(|| line.to_owned())
}

fn symbol_key_name(key: &SymbolKey) -> Option<String> {
    match key {
        SymbolKey::Module(name)
        | SymbolKey::Port(_, name)
        | SymbolKey::Param(_, name)
        | SymbolKey::Global(_, name)
        | SymbolKey::GlobalEnumVariant(_, _, name) => Some(name.clone()),
        SymbolKey::LucidLocal(_, _) | SymbolKey::SvLocal(_, _) => None,
    }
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
}
