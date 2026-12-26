use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Error, ErrorKind},
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock},
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_constraints::{ConstraintFormat, TopPorts, default_board_bitstream_xdc};
use alchitry_diagnostics::{Diagnostic, FileId};
use alchitry_library::{Component, ComponentLibrary};
use lucid_analysis::value::{Bit, BitList, Value, Width};
use lucid_analysis::{
    AnalysisDatabase, Direction, ExternalModule, ModuleInterface, ModuleRef, ParamInfo, PortInfo,
    Project, SourceFile, TopInterface, module_signature, parse_file, project_index, top_interface,
};
use lucid_syntax::format::format as format_lucid;
use salsa::Setter as _;
use sv_adapter::{
    LucidStubSpec, REQUIRED_PARAM_SENTINEL, SvAnalysis, SvBits, SvDirection, SvModule, SvOptions,
    SvRootOverride, SvSource, SvSymbolKey, SvType, analyze, discover_lucid_instantiations,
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
pub struct RenameTarget {
    pub range: TextRange,
    pub current_name: String,
    pub kind_label: &'static str,
    pub occurrence_count: usize,
    pub file_count: usize,
}

pub struct Workspace {
    pub(crate) db: AnalysisDatabase,
    pub(crate) project: Project,
    pub(crate) files: BTreeMap<PathBuf, WorkspaceFile>,
    file_paths_by_id: HashMap<FileId, PathBuf>,
    external_modules: HashMap<String, ExternalModule>,
    next_file_id: u32,
    sv_input_revision: u64,
    cached_sv_input_revision: Option<u64>,
    sv_analysis_revision: u64,
    synced_externals_revision: Option<u64>,
    cached_externals: Vec<ExternalModule>,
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
    pub(crate) hls_input_revision: u64,
    pub(crate) cached_hls_schedule: Option<crate::hls_schedule::CachedHlsSchedule>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

impl Workspace {
    pub fn new() -> Self {
        let mut workspace = Self::new_empty();
        workspace.sync_primitive_stubs();
        workspace
    }

    /// Creates a workspace without eagerly loading both board families' primitive stubs.
    /// Intended for callers that immediately invoke [`Self::load_project`], which loads
    /// only the project board's primitive stubs.
    pub fn new_empty() -> Self {
        let db = AnalysisDatabase::default();
        let project = Project::new(&db, Vec::new(), Vec::new(), Vec::new(), None);
        Self {
            db,
            project,
            files: BTreeMap::new(),
            file_paths_by_id: HashMap::new(),
            external_modules: HashMap::new(),
            next_file_id: 0,
            sv_input_revision: 0,
            cached_sv_input_revision: None,
            sv_analysis_revision: 0,
            synced_externals_revision: None,
            cached_externals: Vec::new(),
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
            hls_input_revision: 0,
            cached_hls_schedule: None,
        }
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
            let affects_sv = is_sv_language(file.language)
                || is_sv_language(language)
                || (file.role == FileRole::Test) != (role == FileRole::Test);
            if file.text != text {
                file.source.set_text(&mut self.db).to(text.clone());
                file.text = text;
            }
            file.language = language;
            file.role = role;
            let file_id = file.id;
            if text_or_language_changed {
                self.cached_acf_parses.remove(&file_id);
            }
            if symbols_changed {
                self.cached_symbols = None;
                self.constraint_cache = None;
                self.hls_input_revision = self.hls_input_revision.wrapping_add(1);
                if language == Language::Lucid {
                    self.sync_lucid_file_lists();
                }
                if affects_sv {
                    self.sv_input_revision = self.sv_input_revision.wrapping_add(1);
                }
            }
            return Ok(file_id);
        }

        let id = FileId(self.next_file_id);
        self.next_file_id = self
            .next_file_id
            .checked_add(1)
            .ok_or_else(|| Error::other("workspace has exhausted its file IDs"))?;
        let source = SourceFile::new(&self.db, id, path.clone(), text.clone());
        self.file_paths_by_id.insert(id, path.clone());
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
        self.hls_input_revision = self.hls_input_revision.wrapping_add(1);
        if language == Language::Lucid {
            self.sync_lucid_file_lists();
        }
        if is_sv_language(language) || role == FileRole::Test {
            self.sv_input_revision = self.sv_input_revision.wrapping_add(1);
        }
        Ok(id)
    }

    pub fn remove_file(&mut self, path: impl AsRef<Path>) -> Option<FileId> {
        let removed = self.files.remove(path.as_ref());
        if let Some(file) = removed {
            self.file_paths_by_id.remove(&file.id);
            self.cached_acf_parses.remove(&file.id);
            self.cached_symbols = None;
            self.constraint_cache = None;
            self.hls_input_revision = self.hls_input_revision.wrapping_add(1);
            if file.language == Language::Lucid {
                self.sync_lucid_file_lists();
            }
            if let Some(info) = self.project_info.as_mut() {
                info.files.retain(|entry| entry.id != file.id);
                if info.top_file == Some(file.id) {
                    info.top_file = None;
                }
            }
            if is_sv_language(file.language) || file.role == FileRole::Test {
                self.sv_input_revision = self.sv_input_revision.wrapping_add(1);
            }
            Some(file.id)
        } else {
            None
        }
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
        self.hls_input_revision = self.hls_input_revision.wrapping_add(1);
    }

    pub fn set_board(&mut self, board: Option<Board>) {
        self.board = board;
        self.sync_primitive_stubs();
        if let Some(info) = self.project_info.as_mut() {
            info.board = board;
        }
        self.constraint_cache = None;
        self.hls_input_revision = self.hls_input_revision.wrapping_add(1);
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
        let externals = self.sync_external_modules();
        self.sync_lucid_project_inputs(externals);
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
                            module.port_list()
                        }
                        lucid_syntax::ast::Item::HlsModule(module)
                            if module.name().is_some_and(|name| name.text() == top) =>
                        {
                            module.port_list()
                        }
                        _ => None,
                    })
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
        if self.lint != enabled {
            self.lint = enabled;
            self.sv_input_revision = self.sv_input_revision.wrapping_add(1);
        }
    }

    pub fn set_python_checker(&mut self, checker: impl PythonChecker + 'static) {
        self.set_python_checker_boxed(Box::new(checker));
    }

    pub fn set_python_checker_boxed(&mut self, checker: Box<dyn PythonChecker>) {
        self.python_checker = Some(checker);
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
        let path = self.file_paths_by_id.get(&id)?;
        self.files.get(path)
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
        self.translate_with(&lucid_sv::TranslateOptions::default())
    }

    /// Returns the HLS target FPGA family derived from the workspace's board.
    pub fn hls_target_family(&self) -> lucid_sv::TargetFamily {
        match self.board.map(Board::family) {
            Some(alchitry_boards::FpgaFamily::Ice40) => lucid_sv::TargetFamily::Ice40,
            Some(alchitry_boards::FpgaFamily::Artix7) => lucid_sv::TargetFamily::Artix7,
            None => lucid_sv::TargetFamily::Generic,
        }
    }

    /// Returns the fastest clock period (in nanoseconds) declared in the
    /// project's parsed `.acf` constraints, if available.
    pub fn hls_clock_period_ns(&self) -> Option<f64> {
        let max_hz = if let Some(cache) = &self.constraint_cache {
            cache
                .set
                .pins
                .iter()
                .filter_map(|pin| pin.attributes.frequency_hz.as_ref().map(|f| f.value))
                .filter(|&hz| hz > 0)
                .max()?
        } else {
            let acf_files: Vec<alchitry_constraints::ConstraintFile> = self
                .files
                .values()
                .filter(|file| file.language == Language::Acf)
                .map(|file| alchitry_constraints::ConstraintFile {
                    file: file.id,
                    path: file.path.clone(),
                    text: file.text.clone(),
                    library: file.role == FileRole::Library,
                })
                .collect();
            if acf_files.is_empty() {
                return None;
            }
            let (set, _) = alchitry_constraints::check_acf(&acf_files, self.board, None);
            set.pins
                .iter()
                .filter_map(|pin| pin.attributes.frequency_hz.as_ref().map(|f| f.value))
                .filter(|&hz| hz > 0)
                .max()?
        };
        Some(1_000_000_000.0 / (max_hz as f64))
    }

    pub fn translate_with(&self, options: &lucid_sv::TranslateOptions) -> lucid_sv::Translation {
        self.translate_with_extra_sv(options, &[])
    }

    /// Translates the Lucid modules (and globals) declared in `file` as a
    /// detached preview independent of `top` and external SV callers, applying
    /// any user-entered parameter overrides for monomorphized modules.
    pub fn translate_file_preview(
        &self,
        file: FileId,
        param_overrides: &HashMap<String, Vec<(String, String)>>,
    ) -> Option<lucid_sv::PreviewTranslation> {
        let entry = self.file(file)?;
        if entry.language != Language::Lucid {
            return None;
        }
        let options = lucid_sv::TranslateOptions {
            target_family: self.hls_target_family(),
            clock_period_ns: self.hls_clock_period_ns(),
            ..lucid_sv::TranslateOptions::default()
        };
        Some(lucid_sv::translate_file_preview(
            &self.db,
            self.project,
            entry.source,
            param_overrides,
            &options,
        ))
    }

    /// Translates the Lucid project to SystemVerilog, automatically discovering
    /// concrete instantiations of Lucid modules inside project SystemVerilog
    /// sources (and testbenches when `options.simulation` is true, plus any
    /// `extra_sv_sources`) so monomorphized modules emit zero-modification SV
    /// dispatch wrappers.
    pub fn translate_with_extra_sv(
        &self,
        options: &lucid_sv::TranslateOptions,
        extra_sv_sources: &[(PathBuf, String)],
    ) -> lucid_sv::Translation {
        let mut base_options = options.clone();
        if base_options.target_family == lucid_sv::TargetFamily::Generic {
            base_options.target_family = self.hls_target_family();
        }
        if base_options.clock_period_ns.is_none() {
            base_options.clock_period_ns = self.hls_clock_period_ns();
        }
        let mut sv_sources: Vec<SvSource> = self
            .files
            .values()
            .filter(|file| {
                file.language == Language::SystemVerilog
                    && matches!(file.role, FileRole::Source | FileRole::Library)
                    || (base_options.simulation
                        && file.language == Language::SystemVerilog
                        && file.role == FileRole::Test)
            })
            .map(|file| SvSource {
                file: file.id,
                path: file.path.clone(),
                text: file.text.clone(),
            })
            .collect();
        for (idx, (path, text)) in extra_sv_sources.iter().enumerate() {
            sv_sources.push(SvSource {
                file: FileId(0xF000_0000u32.saturating_add(idx as u32)),
                path: path.clone(),
                text: text.clone(),
            });
        }
        if sv_sources.is_empty() {
            return lucid_sv::translate_with(&self.db, self.project, &base_options);
        }

        let sv_headers = self.sv_sources(Language::SystemVerilogHeader);
        let lucid_stubs = self.lucid_stub_specs();
        if lucid_stubs.is_empty() {
            return lucid_sv::translate_with(&self.db, self.project, &base_options);
        }

        let mut resolved_options = base_options.clone();
        let mut sv_root_overrides: Vec<sv_adapter::SvRootOverride> = Vec::new();
        let mut seen_root_overrides = HashSet::<(String, Vec<(String, String)>)>::new();

        // Seed SV root overrides from Lucid->SV instantiations first so SV
        // modules instantiated by Lucid are elaborated with Lucid's actual
        // parameter values rather than leaking unused default instantiations.
        for call in lucid_sv::external_sv_instantiations(&self.db, self.project, &resolved_options)
        {
            let key = (call.module.clone(), call.params.clone());
            if seen_root_overrides.insert(key) {
                sv_root_overrides.push(SvRootOverride {
                    module: call.module,
                    params: call.params,
                });
            }
        }

        for _ in 0..8 {
            let discovered = discover_lucid_instantiations(
                &sv_sources,
                &sv_headers,
                &lucid_stubs,
                &sv_root_overrides,
            );
            resolved_options.external_instances = options.external_instances.clone();
            for inst in discovered {
                let ext = lucid_sv::ExternalLucidInstance {
                    module: inst.module,
                    params: inst
                        .params
                        .into_iter()
                        .map(|(name, bits)| (name, sv_bits_to_lucid_param(&bits)))
                        .collect(),
                };
                if !resolved_options.external_instances.contains(&ext) {
                    resolved_options.external_instances.push(ext);
                }
            }

            let sv_calls =
                lucid_sv::external_sv_instantiations(&self.db, self.project, &resolved_options);
            let mut added_root = false;
            for call in sv_calls {
                let key = (call.module.clone(), call.params.clone());
                if seen_root_overrides.insert(key) {
                    sv_root_overrides.push(SvRootOverride {
                        module: call.module,
                        params: call.params,
                    });
                    added_root = true;
                }
            }
            if !added_root {
                break;
            }
        }

        lucid_sv::translate_with(&self.db, self.project, &resolved_options)
    }

    fn lucid_stub_specs(&self) -> Vec<LucidStubSpec> {
        let index = project_index(&self.db, self.project);
        let extern_files = self.project.extern_files(&self.db);
        let mut specs = Vec::new();
        for (name, module_ref) in &index.modules {
            let ModuleRef::Lucid(module_id) = *module_ref else {
                continue;
            };
            if extern_files.contains(&module_id.file(&self.db)) {
                continue;
            }
            let sig = module_signature(&self.db, self.project, module_id);
            let params = sig
                .params
                .iter()
                .map(|param| {
                    let default_expr = param
                        .default
                        .as_ref()
                        .filter(|info| info.constness.is_known())
                        .and_then(|info| lucid_value_to_sv_literal(&info.value))
                        .unwrap_or_else(|| REQUIRED_PARAM_SENTINEL.to_owned());
                    (param.name.clone(), default_expr)
                })
                .collect();
            specs.push(LucidStubSpec {
                name: name.clone(),
                params,
            });
        }
        specs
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
        if self.cached_sv_input_revision == Some(self.sv_input_revision) {
            return;
        }
        let testbench_ids: HashSet<FileId> = self
            .files
            .values()
            .filter(|file| file.role == FileRole::Test)
            .map(|file| file.id)
            .collect();
        let headers = self.sv_sources(Language::SystemVerilogHeader);
        let mut primitive_refs: Vec<(FileId, &Path, &str)> = Vec::new();
        let mut user_sources: Vec<SvSource> = Vec::new();
        for file in self
            .files
            .values()
            .filter(|file| file.language == Language::SystemVerilog)
        {
            if file.role == FileRole::Primitive {
                primitive_refs.push((file.id, file.path.as_path(), file.text.as_str()));
            } else {
                user_sources.push(SvSource {
                    file: file.id,
                    path: file.path.clone(),
                    text: file.text.clone(),
                });
            }
        }
        let primitive_ids: HashSet<FileId> = primitive_refs.iter().map(|(id, _, _)| *id).collect();

        self.cached_sv_analysis = if primitive_refs.is_empty() {
            if user_sources.is_empty() && headers.is_empty() {
                SvAnalysis::default()
            } else {
                analyze(
                    &user_sources,
                    &headers,
                    &SvOptions {
                        lint: self.lint,
                        testbench_files: testbench_ids,
                        ..SvOptions::default()
                    },
                )
            }
        } else if user_sources.is_empty() && headers.is_empty() {
            let (entry, sorted_primitives) = cached_primitive_sv_entry(&primitive_refs);
            remap_sv_analysis(&entry.analysis, &sorted_primitives)
        } else {
            let (entry, sorted_primitives) = cached_primitive_sv_entry(&primitive_refs);
            let mut user_analysis = analyze(
                &user_sources,
                &headers,
                &SvOptions {
                    lint: self.lint,
                    testbench_files: testbench_ids.clone(),
                    ..SvOptions::default()
                },
            );
            let referenced_primitives: HashSet<&str> = user_analysis
                .occurrences
                .iter()
                .filter_map(|occurrence| match &occurrence.key {
                    SvSymbolKey::Module(name) if entry.module_names.contains(name.as_str()) => {
                        Some(name.as_str())
                    }
                    _ => None,
                })
                .collect();
            if referenced_primitives.is_empty() {
                let remapped = remap_sv_analysis(&entry.analysis, &sorted_primitives);
                user_analysis.modules.extend(remapped.modules);
                user_analysis.occurrences.extend(remapped.occurrences);
                user_analysis
            } else if let Some(sliced_primitives) =
                slice_primitive_sources(&sorted_primitives, &entry.indices, &referenced_primitives)
            {
                let mut combined_sources = user_sources;
                combined_sources.extend(sliced_primitives);
                let mut combined = analyze(
                    &combined_sources,
                    &headers,
                    &SvOptions {
                        lint: self.lint,
                        known_modules: Vec::new(),
                        skip_diagnostics_files: primitive_ids.clone(),
                        testbench_files: testbench_ids,
                    },
                );
                combined
                    .modules
                    .retain(|module| !primitive_ids.contains(&module.file));
                let remapped = remap_sv_analysis(&entry.analysis, &sorted_primitives);
                combined.modules.extend(remapped.modules);
                combined.occurrences.extend(remapped.occurrences);
                combined
            } else {
                let mut all_sources = user_sources;
                all_sources.extend(primitive_refs.iter().map(|(file, path, text)| SvSource {
                    file: *file,
                    path: path.to_path_buf(),
                    text: (*text).to_owned(),
                }));
                analyze(
                    &all_sources,
                    &headers,
                    &SvOptions {
                        lint: self.lint,
                        known_modules: Vec::new(),
                        skip_diagnostics_files: primitive_ids,
                        testbench_files: testbench_ids,
                    },
                )
            }
        };
        self.cached_sv_input_revision = Some(self.sv_input_revision);
        self.sv_analysis_revision = self.sv_analysis_revision.wrapping_add(1);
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

    fn ensure_symbols(&mut self) -> &[SymbolOccurrence] {
        if self.cached_symbols.is_none() {
            self.refresh_sv_analysis();
            let externals = self.sync_external_modules();
            self.sync_lucid_project_inputs(externals);
            self.cached_symbols = Some(symbols::collect(self));
        }
        self.cached_symbols.as_deref().unwrap_or(&[])
    }

    pub fn symbol_occurrences(&mut self) -> Vec<SymbolOccurrence> {
        let _ = self.diagnostics();
        self.ensure_symbols().to_vec()
    }

    pub fn occurrence_at(&mut self, file: FileId, offset: TextSize) -> Option<SymbolOccurrence> {
        self.ensure_symbols()
            .iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))
            .cloned()
    }

    pub fn references(&mut self, file: FileId, offset: TextSize) -> Vec<SymbolOccurrence> {
        let occurrences = self.ensure_symbols();
        let Some(target) = occurrences
            .iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))
        else {
            return Vec::new();
        };
        let key = target.key.clone();
        occurrences
            .iter()
            .filter(|occurrence| occurrence.key == key)
            .cloned()
            .collect()
    }

    /// Returns all occurrences in `file` of the symbol at `offset`, matching
    /// both offsets inside a symbol token and an offset sitting right at the
    /// token's end boundary (caret immediately after an identifier).
    pub fn document_highlights(&mut self, file: FileId, offset: TextSize) -> Vec<SymbolOccurrence> {
        let occurrences = self.ensure_symbols();
        let Some(target) = find_occurrence_at(occurrences, file, offset) else {
            return Vec::new();
        };
        let key = target.key.clone();
        let mut seen = HashSet::new();
        occurrences
            .iter()
            .filter(|occurrence| {
                occurrence.file == file && occurrence.key == key && seen.insert(occurrence.range)
            })
            .cloned()
            .collect()
    }

    pub fn definition(&mut self, file: FileId, offset: TextSize) -> Option<SymbolOccurrence> {
        let occurrences = self.ensure_symbols();
        let key = occurrences
            .iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))?
            .key
            .clone();
        occurrences
            .iter()
            .find(|occurrence| occurrence.key == key && occurrence.decl)
            .cloned()
    }

    pub fn prepare_rename(
        &mut self,
        file: FileId,
        offset: TextSize,
    ) -> Result<RenameTarget, String> {
        let (target_range, key, matching) = {
            let occurrences = self.ensure_symbols();
            let Some(target) = find_occurrence_at(occurrences, file, offset) else {
                return Err("no renameable symbol at this position".to_owned());
            };
            let key = target.key.clone();
            let target_range = target.range;
            let matching: Vec<SymbolOccurrence> = occurrences
                .iter()
                .filter(|occurrence| occurrence.key == key)
                .cloned()
                .collect();
            (target_range, key, matching)
        };
        if !matching.iter().any(|occurrence| occurrence.decl) {
            return Err("symbol declaration is outside the workspace".to_owned());
        }
        if matching.iter().any(|occurrence| {
            self.file(occurrence.file).is_some_and(|file| {
                matches!(
                    file.role,
                    FileRole::Library | FileRole::IpStub | FileRole::IpCore
                )
            })
        }) {
            return Err("symbol is used by a read-only component or IP core file".to_owned());
        }
        let current_name = self
            .file(file)
            .and_then(|source| {
                source
                    .text
                    .get(usize::from(target_range.start())..usize::from(target_range.end()))
            })
            .ok_or_else(|| "no renameable symbol at this position".to_owned())?
            .to_owned();
        let mut unique_ranges = HashSet::new();
        let mut unique_files = HashSet::new();
        for occurrence in &matching {
            if unique_ranges.insert((occurrence.file, occurrence.range)) {
                unique_files.insert(occurrence.file);
            }
        }
        let kind_label = self.rename_kind_label(&key);
        Ok(RenameTarget {
            range: target_range,
            current_name,
            kind_label,
            occurrence_count: unique_ranges.len(),
            file_count: unique_files.len(),
        })
    }

    fn rename_kind_label(&self, key: &crate::SymbolKey) -> &'static str {
        match key {
            crate::SymbolKey::Module(_) => "module",
            crate::SymbolKey::Port(_, _) => "port",
            crate::SymbolKey::Param(_, _) => "parameter",
            crate::SymbolKey::Global(_, _) => "global symbol",
            crate::SymbolKey::GlobalEnumVariant(_, _, _) => "enum variant",
            crate::SymbolKey::LocalStructMember(_, _)
            | crate::SymbolKey::GlobalStructMember(_, _, _) => "struct member",
            crate::SymbolKey::SvLocal(_, _) => "signal",
            crate::SymbolKey::LucidLocal(decl_file, decl_range) => {
                self.lucid_local_kind_label(*decl_file, *decl_range)
            }
        }
    }

    fn lucid_local_kind_label(&self, file: FileId, decl_range: TextRange) -> &'static str {
        let Some(source) = self.file(file) else {
            return "signal";
        };
        let parsed = parse_file(&self.db, source.source);
        let root = parsed.syntax_node();
        let Some(token) = root.token_at_offset(decl_range.start()).right_biased() else {
            return "signal";
        };
        for ancestor in token.parent_ancestors() {
            match ancestor.kind() {
                lucid_syntax::SyntaxKind::SIG_DEC => return "signal",
                lucid_syntax::SyntaxKind::VAR_DEC => return "variable",
                lucid_syntax::SyntaxKind::MEM_DEC => return "memory",
                lucid_syntax::SyntaxKind::DFF_DEC => return "dff",
                lucid_syntax::SyntaxKind::CONST_DEC => return "constant",
                lucid_syntax::SyntaxKind::MODULE_INST => return "module instance",
                lucid_syntax::SyntaxKind::STRUCT_DEC => return "struct",
                lucid_syntax::SyntaxKind::ENUM_DEC => return "enum",
                lucid_syntax::SyntaxKind::REPEAT_STAT => return "repeat variable",
                lucid_syntax::SyntaxKind::FOR_STAT => return "for variable",
                _ => {}
            }
        }
        "signal"
    }

    pub fn rename(
        &mut self,
        file: FileId,
        offset: TextSize,
        new_name: &str,
    ) -> Result<Vec<(FileId, TextRange, String)>, String> {
        let occurrences = self.ensure_symbols();
        let Some(target) = find_occurrence_at(occurrences, file, offset) else {
            return Err("no renameable symbol at this position".to_owned());
        };
        let key = target.key.clone();
        let occurrences: Vec<_> = occurrences
            .iter()
            .filter(|occurrence| occurrence.key == key)
            .cloned()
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
        if self.synced_externals_revision == Some(self.sv_analysis_revision) {
            return self.cached_externals.clone();
        }
        let mut modules = self.cached_sv_analysis.modules.clone();
        modules.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.file.cmp(&right.file))
                .then_with(|| left.name_range.start().cmp(&right.name_range.start()))
        });
        let mut seen = HashSet::new();
        let externals: Vec<ExternalModule> = modules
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
            .collect();
        self.cached_externals = externals.clone();
        self.synced_externals_revision = Some(self.sv_analysis_revision);
        externals
    }

    pub(crate) fn sync_lucid_file_lists(&mut self) {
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
    }

    pub(crate) fn sync_lucid_project_inputs(&mut self, externals: Vec<ExternalModule>) {
        self.sync_lucid_file_lists();
        if self.project.externals(&self.db).as_slice() != externals.as_slice() {
            self.project.set_externals(&mut self.db).to(externals);
        }
    }
}

fn find_occurrence_at(
    occurrences: &[SymbolOccurrence],
    file: FileId,
    offset: TextSize,
) -> Option<&SymbolOccurrence> {
    occurrences
        .iter()
        .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))
        .or_else(|| {
            occurrences.iter().find(|occurrence| {
                occurrence.file == file && occurrence.range.contains_inclusive(offset)
            })
        })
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

const fn is_sv_language(language: Language) -> bool {
    matches!(
        language,
        Language::SystemVerilog | Language::SystemVerilogHeader
    )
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

fn sv_bits_to_lucid_param(value: &SvBits) -> Value {
    let raw = BitList::new(
        value
            .bits
            .iter()
            .map(|bit| if *bit { Bit::B1 } else { Bit::B0 })
            .collect(),
        value.signed,
    );
    // SystemVerilog unsized integer literals (e.g. `#(.SIZE(16))`) elaborate as
    // 32-bit signed `int`. Narrow them to Lucid's minimum-bit literal width so
    // concatenations and widths inside Lucid behave like native Lucid literals.
    if value.bits.len() == 32
        && value.signed
        && let Some(int) = raw.to_bigint(true)
    {
        let width = BitList::minimum_bits(&int);
        let signed = value.bits.last().copied().unwrap_or(false);
        return Value::Bits(BitList::from_bigint(&int, width, signed));
    }
    Value::Bits(raw)
}

fn lucid_value_to_sv_literal(value: &Value) -> Option<String> {
    match value {
        Value::Bits(bits) => {
            if bits.bits.is_empty() {
                return None;
            }
            let digits = bits
                .bits
                .iter()
                .rev()
                .map(|bit| bit.as_char())
                .collect::<String>();
            Some(format!(
                "{}'{}b{digits}",
                bits.width(),
                if bits.signed { "s" } else { "" }
            ))
        }
        Value::Array(values) => Some(format!(
            "{{{}}}",
            values
                .iter()
                .rev()
                .map(lucid_value_to_sv_literal)
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        )),
        _ => None,
    }
}

struct PrimitiveStubIndex {
    preamble: Range<usize>,
    modules: HashMap<String, Range<usize>>,
}

struct CachedPrimitiveEntry {
    analysis: SvAnalysis,
    module_names: HashSet<String>,
    indices: Vec<PrimitiveStubIndex>,
}

/// Warms the process-wide primitive stub SystemVerilog analysis cache for the
/// bundled FPGA families. Safe to call from a background thread at startup.
pub fn warm_primitive_sv_cache() {
    let library = ComponentLibrary::default();
    for family in [FpgaFamily::Artix7, FpgaFamily::Ice40] {
        let stubs = library.primitive_stubs(Some(family));
        let refs: Vec<(FileId, &Path, &str)> = stubs
            .iter()
            .enumerate()
            .map(|(index, stub)| {
                (
                    FileId(index as u32),
                    Path::new(&stub.path),
                    stub.text.as_str(),
                )
            })
            .collect();
        let _ = cached_primitive_sv_entry(&refs);
    }
}

fn index_primitive_stub(text: &str) -> PrimitiveStubIndex {
    let mut preamble_end = 0usize;
    let mut saw_first_module = false;
    let mut current: Option<(String, usize)> = None;
    let mut modules = HashMap::new();
    let mut offset = 0usize;

    for raw_line in text.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);

        if current.is_none() {
            if let Some(rest) = line.strip_prefix("module ") {
                let trimmed = rest.trim_start();
                let name_len = trimmed
                    .bytes()
                    .take_while(|byte| {
                        byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'$'
                    })
                    .count();
                if name_len > 0 {
                    if !saw_first_module {
                        preamble_end = line_start;
                        saw_first_module = true;
                    }
                    let name = trimmed[..name_len].to_owned();
                    current = Some((name, line_start));
                }
            }
        } else if line.trim() == "endmodule"
            && let Some((name, start)) = current.take()
        {
            modules.insert(name, start..offset);
        }
    }

    PrimitiveStubIndex {
        preamble: 0..preamble_end,
        modules,
    }
}

fn slice_primitive_sources(
    sorted_primitives: &[(FileId, &Path, &str)],
    indices: &[PrimitiveStubIndex],
    referenced: &HashSet<&str>,
) -> Option<Vec<SvSource>> {
    if sorted_primitives.len() != indices.len() {
        return None;
    }
    let mut covered: HashSet<&str> = HashSet::new();
    let mut sliced = Vec::new();
    for ((file, path, text), index) in sorted_primitives.iter().zip(indices) {
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for &name in referenced {
            if let Some(range) = index.modules.get(name) {
                ranges.push(range.clone());
                covered.insert(name);
            }
        }
        if ranges.is_empty() {
            continue;
        }
        ranges.sort_by_key(|range| range.start);
        let capacity =
            index.preamble.len() + ranges.iter().map(|range| range.len() + 1).sum::<usize>();
        let mut snippet = String::with_capacity(capacity);
        snippet.push_str(&text[index.preamble.clone()]);
        for range in ranges {
            snippet.push('\n');
            snippet.push_str(&text[range]);
        }
        sliced.push(SvSource {
            file: *file,
            path: path.to_path_buf(),
            text: snippet,
        });
    }
    (covered.len() == referenced.len()).then_some(sliced)
}

fn cached_primitive_sv_entry<'a>(
    primitive_refs: &[(FileId, &'a Path, &'a str)],
) -> (Arc<CachedPrimitiveEntry>, Vec<(FileId, &'a Path, &'a str)>) {
    type CacheSlot = Arc<OnceLock<Arc<CachedPrimitiveEntry>>>;
    type PrimitiveSvCache = Vec<(Vec<(PathBuf, String)>, CacheSlot)>;
    static CACHE: LazyLock<Mutex<PrimitiveSvCache>> = LazyLock::new(|| Mutex::new(Vec::new()));

    let mut sorted: Vec<(FileId, &'a Path, &'a str)> = primitive_refs.to_vec();
    sorted.sort_by(|left, right| left.1.cmp(right.1));

    let slot = {
        let mut guard = CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, existing)) = guard.iter().find(|(keys, _)| {
            keys.len() == sorted.len()
                && keys
                    .iter()
                    .zip(&sorted)
                    .all(|((k_path, k_text), (_, path, text))| {
                        k_path.as_path() == *path && k_text.as_str() == *text
                    })
        }) {
            Arc::clone(existing)
        } else {
            let key: Vec<(PathBuf, String)> = sorted
                .iter()
                .map(|(_, path, text)| (path.to_path_buf(), (*text).to_owned()))
                .collect();
            let slot = Arc::new(OnceLock::new());
            guard.push((key, Arc::clone(&slot)));
            slot
        }
    };

    let entry = Arc::clone(slot.get_or_init(|| {
        let canonical_sources: Vec<SvSource> = sorted
            .iter()
            .enumerate()
            .map(|(index, (_, path, text))| SvSource {
                file: FileId(index as u32),
                path: path.to_path_buf(),
                text: (*text).to_owned(),
            })
            .collect();
        let skip_ids: HashSet<FileId> =
            canonical_sources.iter().map(|source| source.file).collect();
        let analysis = analyze(
            &canonical_sources,
            &[],
            &SvOptions {
                lint: false,
                known_modules: Vec::new(),
                skip_diagnostics_files: skip_ids,
                testbench_files: HashSet::new(),
            },
        );
        let module_names = analysis
            .modules
            .iter()
            .map(|module| module.name.clone())
            .collect();
        let indices = sorted
            .iter()
            .map(|(_, _, text)| index_primitive_stub(text))
            .collect();
        Arc::new(CachedPrimitiveEntry {
            analysis,
            module_names,
            indices,
        })
    }));

    (entry, sorted)
}

fn remap_sv_analysis(
    analysis: &SvAnalysis,
    sorted_primitives: &[(FileId, &Path, &str)],
) -> SvAnalysis {
    let mut remapped = analysis.clone();
    let remap = |file: FileId| -> FileId {
        sorted_primitives
            .get(file.0 as usize)
            .map_or(file, |(id, _, _)| *id)
    };
    for module in &mut remapped.modules {
        module.file = remap(module.file);
    }
    for occurrence in &mut remapped.occurrences {
        occurrence.file = remap(occurrence.file);
        if let SvSymbolKey::Local(file, _) = &mut occurrence.key {
            *file = remap(*file);
        }
    }
    remapped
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

    #[test]
    fn sliced_primitive_stub_analysis_matches_full_stub_diagnostics_and_modules() {
        use std::collections::HashSet;
        use sv_adapter::{SvOptions, SvSource, analyze};

        super::warm_primitive_sv_cache();

        let mut workspace = Workspace::new_empty();
        workspace.set_board(Some(super::Board::Au));
        let sv_file = workspace
            .upsert_file(
                "rtl/diff_out.sv",
                "module diff_out(input logic i, output logic p, output logic n);\n    OBUFDS u_buf(.I(i), .O(p), .OB(n));\n    OBUFDS u_bad(.I(i), .NO_SUCH_PORT(p));\nendmodule\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.refresh_sv_analysis();

        let all_sources: Vec<SvSource> = workspace
            .files()
            .filter(|file| file.language == Language::SystemVerilog)
            .map(|file| SvSource {
                file: file.id,
                path: file.path.clone(),
                text: file.text.clone(),
            })
            .collect();
        let primitive_ids: HashSet<_> = workspace
            .files()
            .filter(|file| file.role == FileRole::Primitive)
            .map(|file| file.id)
            .collect();
        let full = analyze(
            &all_sources,
            &[],
            &SvOptions {
                lint: true,
                known_modules: Vec::new(),
                skip_diagnostics_files: primitive_ids,
                testbench_files: HashSet::new(),
            },
        );

        let sliced = &workspace.cached_sv_analysis;
        assert_eq!(sliced.diagnostics, full.diagnostics);
        assert_eq!(sliced.occurrences, full.occurrences);
        assert_eq!(sliced.modules.len(), full.modules.len());
        assert!(
            sliced
                .diagnostics
                .iter()
                .any(|diag| diag.file == sv_file && diag.message.contains("NO_SUCH_PORT"))
        );
        assert!(
            sliced
                .diagnostics
                .iter()
                .all(|diag| diag.code != "unknown-definition")
        );
    }
}
