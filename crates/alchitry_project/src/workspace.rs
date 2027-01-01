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
use lucid_analysis::value::{Bit, BitList, StructMember, StructType, Value, Width};
use lucid_analysis::{
    AnalysisDatabase, Direction, ExternalModule, ModuleInterface, ModuleRef, ParamInfo, PortInfo,
    Project, SourceFile, TopInterface, module_signature_with_sim, parse_file, project_index,
    top_interface,
};
use lucid_syntax::format::format as format_lucid;
use salsa::Setter as _;
use sv_adapter::{
    LucidStubParam, LucidStubSpec, REQUIRED_PARAM_SENTINEL, SvAnalysis, SvBits, SvDiagnosticFix,
    SvDirection, SvElaborationSession, SvFormatOptions, SvLintCache, SvModule, SvOptions,
    SvRootOverride, SvSource, SvSymbolKey, SvType, analyze, analyze_with_cache,
    extract_module_names,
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
    pub sv_defines: Vec<(String, String)>,
    pub sv_include_dirs: Vec<PathBuf>,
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
    pub(crate) sv_input_revision: u64,
    cached_sv_input_revision: Option<u64>,
    pub(crate) lucid_input_revision: u64,
    cached_lucid_primitives_revision: Option<u64>,
    cached_loaded_primitives: HashSet<String>,
    cached_lucid_sv_stubs: lucid_sv::SynthesizedSvStubs,
    cached_sv_top_modules: Vec<String>,
    sv_lint_cache: SvLintCache,
    pub(crate) cached_sv_completion_index: sv_adapter::SvCompletionIndex,
    pub(crate) cached_sv_completion_revision: Option<(u64, u64)>,
    pub(crate) cached_sv_elab_session: Option<(u64, u64, Option<sv_adapter::SvElaborationSession>)>,
    pub(crate) sv_elab_session_builds: usize,
    sv_analysis_revision: u64,
    synced_externals_revision: Option<u64>,
    cached_externals: Vec<ExternalModule>,
    pub(crate) cached_sv_analysis: SvAnalysis,
    pub(crate) cached_symbols: Option<Vec<SymbolOccurrence>>,
    cached_acf_parses: HashMap<FileId, acf_syntax::Parse>,
    lint: bool,
    pub(crate) sv_defines: Vec<(String, String)>,
    pub(crate) sv_include_dirs: Vec<PathBuf>,
    pub(crate) board: Option<Board>,
    pub(crate) bitstream_xdc: Option<String>,
    pub(crate) project_default_top: Option<String>,
    pub(crate) top_override: Option<String>,
    pub(crate) project_root: Option<PathBuf>,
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
            lucid_input_revision: 0,
            cached_lucid_primitives_revision: None,
            cached_loaded_primitives: HashSet::new(),
            cached_lucid_sv_stubs: lucid_sv::SynthesizedSvStubs::default(),
            cached_sv_top_modules: Vec::new(),
            sv_lint_cache: SvLintCache::default(),
            cached_sv_completion_index: sv_adapter::SvCompletionIndex::default(),
            cached_sv_completion_revision: None,
            cached_sv_elab_session: None,
            sv_elab_session_builds: 0,
            sv_analysis_revision: 0,
            synced_externals_revision: None,
            cached_externals: Vec::new(),
            cached_sv_analysis: SvAnalysis::default(),
            cached_symbols: None,
            cached_acf_parses: HashMap::new(),
            lint: true,
            sv_defines: Vec::new(),
            sv_include_dirs: Vec::new(),
            board: None,
            bitstream_xdc: None,
            project_default_top: None,
            top_override: None,
            project_root: None,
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
                    self.lucid_input_revision = self.lucid_input_revision.wrapping_add(1);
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
            self.lucid_input_revision = self.lucid_input_revision.wrapping_add(1);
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
                self.lucid_input_revision = self.lucid_input_revision.wrapping_add(1);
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
        self.lucid_input_revision = self.lucid_input_revision.wrapping_add(1);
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

    pub fn sv_defines(&self) -> &[(String, String)] {
        &self.sv_defines
    }

    pub fn set_sv_defines(&mut self, defines: Vec<(String, String)>) {
        if self.sv_defines != defines {
            self.sv_defines = defines.clone();
            if let Some(info) = self.project_info.as_mut() {
                info.sv_defines = defines;
            }
            self.sv_input_revision = self.sv_input_revision.wrapping_add(1);
            self.cached_symbols = None;
        }
    }

    pub fn sv_include_dirs(&self) -> &[PathBuf] {
        &self.sv_include_dirs
    }

    pub fn set_sv_include_dirs(&mut self, dirs: Vec<PathBuf>) {
        if self.sv_include_dirs != dirs {
            self.sv_include_dirs = dirs.clone();
            if let Some(info) = self.project_info.as_mut() {
                info.sv_include_dirs = dirs;
            }
            self.sv_input_revision = self.sv_input_revision.wrapping_add(1);
            self.cached_symbols = None;
        }
    }

    /// Returns the canonical SystemVerilog include search directories: the project's
    /// `source/` directory (when applicable) followed by every configured `sv_include_dirs`
    /// entry. Entries are never re-joined with the project root because `.alp` loading
    /// already resolves relative `includeDirs` against the `.alp` directory once.
    pub fn resolved_sv_include_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        let project_root = self.project_root.as_deref().or_else(|| {
            self.project_info
                .as_ref()
                .and_then(|info| info.path.parent())
        });
        if let Some(root) = project_root {
            let source_root = root.join(crate::SOURCE_DIR);
            if !source_root.as_os_str().is_empty() {
                dirs.push(source_root);
            }
        } else if !self.files.is_empty() {
            dirs.push(PathBuf::from(crate::SOURCE_DIR));
        }
        for dir in &self.sv_include_dirs {
            if !dir.as_os_str().is_empty() && !dirs.contains(dir) {
                dirs.push(dir.clone());
            }
        }
        dirs
    }

    pub fn sv_diagnostic_fixes(&mut self) -> Vec<SvDiagnosticFix> {
        self.refresh_sv_analysis();
        self.cached_sv_analysis.diagnostic_fixes.clone()
    }

    pub fn sv_module_names(&mut self, file: FileId) -> Vec<String> {
        if let Some(entry) = self.file(file)
            && entry.role == FileRole::Primitive
        {
            let cached = cached_primitive_stub_file(&entry.path, &entry.text);
            let mut names: Vec<String> = cached.index.modules.keys().cloned().collect();
            names.sort();
            return names;
        }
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
            sv_defines: self.sv_defines.clone(),
            sv_include_dirs: self.sv_include_dirs.clone(),
        }
    }

    pub fn translate(&self) -> lucid_sv::Translation {
        self.translate_with(&lucid_sv::TranslateOptions::default())
    }

    /// Returns primary clock constraints parsed from native `.xdc` / `.sdc` files
    /// compatible with the selected board (or all native XDC/SDC files when no board is set),
    /// plus any `native { ... }` blocks declared in `.acf` files.
    pub fn native_clock_constraints(&self) -> Vec<alchitry_constraints::NativeClockConstraint> {
        let mut clocks = Vec::new();
        for file in self.files.values() {
            if let Language::NativeConstraint(format) = file.language
                && matches!(
                    format,
                    alchitry_constraints::ConstraintFormat::Xdc
                        | alchitry_constraints::ConstraintFormat::Sdc
                )
                && self
                    .board
                    .is_none_or(|board| format.supports_family(board.family()))
            {
                clocks.extend(alchitry_constraints::parse_native_clock_constraints(
                    &file.text,
                ));
            }
        }
        if let Some(cache) = &self.constraint_cache {
            for block in &cache.set.native {
                clocks.extend(alchitry_constraints::parse_native_clock_constraints(
                    &block.text,
                ));
            }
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
            if !acf_files.is_empty() {
                let (set, _) = alchitry_constraints::check_acf(&acf_files, self.board, None);
                for block in &set.native {
                    clocks.extend(alchitry_constraints::parse_native_clock_constraints(
                        &block.text,
                    ));
                }
            }
        }
        clocks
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
    /// project's parsed `.acf` constraints, falling back to native `.xdc` / `.sdc`
    /// `create_clock -period <ns>` constraints when no `.acf` clock exists.
    pub fn hls_clock_period_ns(&self) -> Option<f64> {
        let acf_max_hz = if let Some(cache) = &self.constraint_cache {
            cache
                .set
                .pins
                .iter()
                .filter_map(|pin| pin.attributes.frequency_hz.as_ref().map(|f| f.value))
                .filter(|&hz| hz > 0)
                .max()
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
                None
            } else {
                let (set, _) = alchitry_constraints::check_acf(&acf_files, self.board, None);
                set.pins
                    .iter()
                    .filter_map(|pin| pin.attributes.frequency_hz.as_ref().map(|f| f.value))
                    .filter(|&hz| hz > 0)
                    .max()
            }
        };
        if let Some(max_hz) = acf_max_hz {
            return Some(1_000_000_000.0 / (max_hz as f64));
        }
        self.native_clock_constraints()
            .into_iter()
            .map(|c| c.period_ns)
            .filter(|period| period.is_finite() && *period > 0.0)
            .min_by(f64::total_cmp)
    }

    /// Extracts timing source-map and CDC metadata for every non-test SystemVerilog/Verilog
    /// module in the workspace, ready to merge into `lucid_sv::NameMap.sv_modules`.
    pub fn sv_timing_name_map_modules(&self) -> Vec<lucid_sv::ModuleName> {
        let mut sv_sources = Vec::new();
        let mut sv_headers = Vec::new();
        for file in self.files.values() {
            if !matches!(file.role, FileRole::Source | FileRole::Library) {
                continue;
            }
            match file.language {
                Language::SystemVerilog => sv_sources.push(sv_adapter::SvSource {
                    file: file.id,
                    path: file.path.clone(),
                    text: file.text.clone(),
                }),
                Language::SystemVerilogHeader => sv_headers.push(sv_adapter::SvSource {
                    file: file.id,
                    path: file.path.clone(),
                    text: file.text.clone(),
                }),
                _ => {}
            }
        }
        if sv_sources.is_empty() {
            return Vec::new();
        }
        let extra_sources = self.synthetic_lucid_globals_source();
        let lucid_by_sv: HashMap<String, String> =
            lucid_analysis::project_index(&self.db, self.project)
                .modules
                .iter()
                .filter(|(_, mref)| matches!(mref, lucid_analysis::ModuleRef::Lucid(_)))
                .map(|(lucid_name, _)| (lucid_sv::sv_signal_name(lucid_name), lucid_name.clone()))
                .collect();

        let include_dirs = self.resolved_sv_include_dirs();

        let infos = sv_adapter::extract_sv_timing_info(
            &sv_sources,
            &sv_headers,
            &self.sv_defines,
            &include_dirs,
            &extra_sources,
        );
        infos
            .into_iter()
            .map(|info| {
                let file_str = info.file.display().to_string();
                let signals = info
                    .signals
                    .into_iter()
                    .map(|sig| lucid_sv::SignalName {
                        lucid_name: sig.name.clone(),
                        sv_name: sig.name,
                        kind: sig.kind,
                        start: sig.start,
                        end: sig.end,
                        shape: sig.shape.map(convert_sv_timing_shape),
                        dims: sig.dims,
                        signed: sig.signed,
                    })
                    .collect();
                let instances = info
                    .instances
                    .into_iter()
                    .map(|inst| {
                        let lucid_mod = lucid_by_sv
                            .get(&inst.module_name)
                            .cloned()
                            .unwrap_or_else(|| inst.module_name.clone());
                        lucid_sv::InstanceName {
                            lucid_name: inst.instance_name.clone(),
                            sv_name: inst.instance_name,
                            lucid_module: lucid_mod,
                            sv_module: inst.module_name,
                            array_dims: inst.array_dims,
                            start: inst.start,
                            end: inst.end,
                        }
                    })
                    .collect();
                let timing_constraints = info
                    .timing_constraints
                    .into_iter()
                    .map(convert_sv_cdc_constraint)
                    .collect();
                lucid_sv::ModuleName {
                    lucid_module: info.name.clone(),
                    lucid_file: file_str.clone(),
                    sv_module: info.name,
                    sv_file: file_str,
                    signals,
                    instances,
                    timing_constraints,
                }
            })
            .collect()
    }

    pub(crate) fn sv_elaboration_session(&self) -> Option<SvElaborationSession> {
        let (sv_sources, sv_headers) = self.sv_context_sources_and_headers();
        if sv_sources.is_empty() {
            return None;
        }
        let lucid_stubs = self.lucid_stub_specs();
        let extra_globals = self.synthetic_lucid_globals_source();
        let include_dirs = self.resolved_sv_include_dirs();
        SvElaborationSession::new_with_config(
            &sv_sources,
            &sv_headers,
            &lucid_stubs,
            &self.sv_defines,
            &include_dirs,
            extra_globals.as_slice(),
        )
    }

    pub(crate) fn ensure_cached_sv_elab_session(&mut self) {
        let rev_key = (self.sv_input_revision, self.lucid_input_revision);
        let up_to_date = self
            .cached_sv_elab_session
            .as_ref()
            .is_some_and(|(sv_rev, lucid_rev, _)| (*sv_rev, *lucid_rev) == rev_key);
        if up_to_date {
            return;
        }
        let session = self.sv_elaboration_session();
        self.sv_elab_session_builds = self.sv_elab_session_builds.saturating_add(1);
        self.cached_sv_elab_session = Some((rev_key.0, rev_key.1, session));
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
        let lucid_stubs = self.lucid_stub_specs_with_sim(base_options.simulation);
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

        let extra_globals = self.synthetic_lucid_globals_source();
        let include_dirs = self.resolved_sv_include_dirs();
        for _ in 0..8 {
            let discovered = sv_adapter::discover_lucid_instantiations_with_config(
                &sv_sources,
                &sv_headers,
                &lucid_stubs,
                &sv_root_overrides,
                &self.sv_defines,
                &include_dirs,
                extra_globals.as_slice(),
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

        // Concretely elaborate any overridden SV module whose ports depend on
        // module localparams or parameter-dependent typedefs so Lucid callers
        // emit exact overridden port net widths instead of default widths.
        let index = project_index(&self.db, self.project);
        let overrides_needing_elab: Vec<&SvRootOverride> = sv_root_overrides
            .iter()
            .filter(|ov| {
                let key = (ov.module.clone(), ov.params.clone());
                if resolved_options.external_sv_overrides.contains_key(&key) {
                    return false;
                }
                matches!(
                    index.module(&ov.module),
                    Some(ModuleRef::External(ext))
                        if ext.interface(&self.db).ports.iter().any(|p| p.sv_dims_default_only)
                )
            })
            .collect();
        if !overrides_needing_elab.is_empty()
            && let Some(session) = SvElaborationSession::new_with_config(
                &sv_sources,
                &sv_headers,
                &lucid_stubs,
                &self.sv_defines,
                &include_dirs,
                extra_globals.as_slice(),
            )
        {
            for ov in overrides_needing_elab {
                if let Some(elaborated) = session.elaborate_module_interface(&ov.module, &ov.params)
                {
                    resolved_options.external_sv_overrides.insert(
                        (ov.module.clone(), ov.params.clone()),
                        module_interface(&elaborated),
                    );
                }
            }
        }

        lucid_sv::translate_with(&self.db, self.project, &resolved_options)
    }

    pub(crate) fn lucid_stub_specs(&self) -> Vec<LucidStubSpec> {
        self.lucid_stub_specs_with_sim(false)
    }

    fn lucid_stub_specs_with_sim(&self, simulation: bool) -> Vec<LucidStubSpec> {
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
            let sig = module_signature_with_sim(&self.db, self.project, module_id, simulation);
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
                    LucidStubParam {
                        lucid_name: param.name.clone(),
                        sv_name: lucid_sv::sv_signal_name(&param.name),
                        default_expr,
                    }
                })
                .collect();
            specs.push(LucidStubSpec {
                name: name.clone(),
                sv_name: lucid_sv::sv_signal_name(name),
                params,
            });
        }
        specs
    }

    pub(crate) fn synthetic_lucid_globals_source(&self) -> Vec<SvSource> {
        let Some(globals_sv) = self.cached_lucid_sv_stubs.globals_sv.as_ref() else {
            return Vec::new();
        };
        vec![SvSource {
            file: FileId(u32::MAX - 10),
            path: PathBuf::from("__alchitry_lucid_globals.sv"),
            text: globals_sv.clone(),
        }]
    }

    pub fn is_lucid_module(&mut self, name: &str) -> bool {
        self.sync_lucid_file_lists();
        matches!(
            project_index(&self.db, self.project).module(name),
            Some(ModuleRef::Lucid(_))
        )
    }

    pub fn test_files(&self) -> Vec<WorkspaceFile> {
        self.files
            .values()
            .filter(|file| file.role == FileRole::Test)
            .cloned()
            .collect()
    }

    pub fn module_declarations_in_file(&mut self, file: FileId) -> Vec<crate::ModuleDeclaration> {
        let Some(workspace_file) = self.file(file).cloned() else {
            return Vec::new();
        };
        match workspace_file.language {
            Language::Lucid => crate::module_declarations(
                workspace_file.language,
                &workspace_file.path,
                &workspace_file.text,
            ),
            Language::SystemVerilog => {
                self.refresh_sv_analysis();
                let decls: Vec<_> = self
                    .cached_sv_analysis
                    .modules
                    .iter()
                    .filter(|module| module.file == file)
                    .map(crate::module_declaration_from_sv)
                    .collect();
                if !decls.is_empty() || workspace_file.role != FileRole::Primitive {
                    decls
                } else {
                    let (sv_sources, sv_headers) = self.sv_context_sources_and_headers();
                    crate::module_declarations_with_sv_context(
                        workspace_file.language,
                        &workspace_file.path,
                        &workspace_file.text,
                        &sv_sources,
                        &sv_headers,
                    )
                }
            }
            _ => Vec::new(),
        }
    }

    pub fn find_module_declaration(&mut self, name: &str) -> Option<crate::ModuleDeclaration> {
        let file_ids: Vec<FileId> = self
            .files
            .values()
            .filter(|file| {
                !matches!(file.role, FileRole::Primitive | FileRole::Test)
                    && matches!(file.language, Language::Lucid | Language::SystemVerilog)
            })
            .map(|file| file.id)
            .collect();
        for file_id in file_ids {
            if let Some(decl) = self
                .module_declarations_in_file(file_id)
                .into_iter()
                .find(|decl| decl.name == name)
            {
                return Some(decl);
            }
        }
        None
    }

    pub(crate) fn sv_context_sources_and_headers(&self) -> (Vec<SvSource>, Vec<SvSource>) {
        let mut sources = Vec::new();
        let mut headers = Vec::new();
        for file in self.files.values() {
            if file.role == FileRole::Primitive {
                continue;
            }
            match file.language {
                Language::SystemVerilog => sources.push(SvSource {
                    file: file.id,
                    path: file.path.clone(),
                    text: file.text.clone(),
                }),
                Language::SystemVerilogHeader => headers.push(SvSource {
                    file: file.id,
                    path: file.path.clone(),
                    text: file.text.clone(),
                }),
                _ => {}
            }
        }
        (sources, headers)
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

        let is_external = matches!(
            project_index(&self.db, self.project).module(module),
            Some(ModuleRef::External(_))
        );
        if is_external
            && let Some(sv_module) = self
                .cached_sv_analysis
                .modules
                .iter()
                .find(|candidate| candidate.name == module)
                .cloned()
        {
            return self.elaborate_sv_sim_target(&sv_module, overrides);
        }

        let (interface, structs) =
            lucid_analysis::target_interface(&self.db, self.project, module, overrides)?;
        Ok(SimInterface {
            sv_module: module.to_owned(),
            interface,
            structs,
        })
    }

    /// Returns overridable parameter names for `module` in declaration order
    /// (for mapping positional `#(...)` overrides in SystemVerilog testbenches).
    pub fn module_parameter_names(&mut self, module: &str) -> Vec<String> {
        self.refresh_sv_analysis();
        let externals = self.sync_external_modules();
        self.sync_lucid_project_inputs(externals);

        if let Some(sv_module) = self
            .cached_sv_analysis
            .modules
            .iter()
            .find(|candidate| candidate.name == module)
        {
            return sv_module
                .params
                .iter()
                .filter(|param| !param.local)
                .map(|param| param.name.clone())
                .collect();
        }
        if let Some(ModuleRef::Lucid(module_id)) =
            project_index(&self.db, self.project).module(module)
        {
            return lucid_analysis::module_signature_with_sim(
                &self.db,
                self.project,
                module_id,
                true,
            )
            .params
            .iter()
            .map(|param| param.name.clone())
            .collect();
        }
        Vec::new()
    }

    fn elaborate_sv_sim_target(
        &self,
        sv_module: &SvModule,
        overrides: &[(String, Value)],
    ) -> Result<SimInterface, Vec<String>> {
        let mut errors = Vec::new();
        let overridable: Vec<&sv_adapter::SvParam> = sv_module
            .params
            .iter()
            .filter(|param| !param.local)
            .collect();
        let mut override_map = HashMap::<&str, &Value>::new();
        for (name, value) in overrides {
            if !overridable.iter().any(|param| param.name == *name) {
                errors.push(format!(
                    "Unknown parameter '{name}' on target module '{}'",
                    sv_module.name
                ));
                continue;
            }
            if value.integer().is_none() {
                errors.push(format!("Parameter '{name}' must be an integer"));
                continue;
            }
            override_map.insert(name.as_str(), value);
        }
        for param in &overridable {
            if !override_map.contains_key(param.name.as_str()) && !param.has_default {
                errors.push(format!(
                    "Missing required parameter '{}' on target module '{}'",
                    param.name, sv_module.name
                ));
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }

        let sv_overrides: Vec<(String, String)> = overrides
            .iter()
            .filter_map(|(name, value)| {
                let literal = value
                    .integer()
                    .map(|int| int.to_string())
                    .or_else(|| lucid_value_to_sv_literal(value))?;
                Some((name.clone(), literal))
            })
            .collect();

        let elaborated = if sv_overrides.is_empty() {
            sv_module.clone()
        } else {
            let (sv_sources, sv_headers) = self.sv_context_sources_and_headers();
            let lucid_stubs = self.lucid_stub_specs();
            let extra_globals = self.synthetic_lucid_globals_source();
            let include_dirs = self.resolved_sv_include_dirs();
            let Some(session) = SvElaborationSession::new_with_config(
                &sv_sources,
                &sv_headers,
                &lucid_stubs,
                &self.sv_defines,
                &include_dirs,
                extra_globals.as_slice(),
            ) else {
                return Err(vec![format!(
                    "Unable to elaborate SystemVerilog target module '{}'",
                    sv_module.name
                )]);
            };
            session
                .elaborate_module_interface(&sv_module.name, &sv_overrides)
                .ok_or_else(|| {
                    vec![format!(
                        "Unable to elaborate SystemVerilog target module '{}' with supplied parameter overrides",
                        sv_module.name
                    )]
                })?
        };

        let (interface, structs) = sv_module_to_sim_interface(&elaborated);
        Ok(SimInterface {
            sv_module: elaborated.name,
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

    pub(crate) fn primitive_module_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for file in self.files.values().filter(|file| {
            file.language == Language::SystemVerilog && file.role == FileRole::Primitive
        }) {
            let cached = cached_primitive_stub_file(file.path.as_path(), file.text.as_str());
            names.extend(cached.index.modules.keys().cloned());
        }
        names
    }

    fn collect_primitive_files(&self) -> Vec<(FileId, Arc<CachedPrimitiveStubFile>)> {
        let mut primitive_files: Vec<(FileId, Arc<CachedPrimitiveStubFile>)> = self
            .files
            .values()
            .filter(|file| {
                file.language == Language::SystemVerilog && file.role == FileRole::Primitive
            })
            .map(|file| {
                (
                    file.id,
                    cached_primitive_stub_file(file.path.as_path(), file.text.as_str()),
                )
            })
            .collect();
        primitive_files.sort_by(|left, right| left.1.path.cmp(&right.1.path));
        primitive_files
    }

    fn referenced_lucid_primitives(
        &self,
        primitive_files: &[(FileId, Arc<CachedPrimitiveStubFile>)],
    ) -> HashSet<String> {
        let mut referenced = HashSet::new();
        if primitive_files.is_empty() {
            return referenced;
        }
        let has_primitive = |name: &str| {
            primitive_files
                .iter()
                .any(|(_, stub)| stub.index.modules.contains_key(name))
        };
        if let Some(top) = self.effective_top()
            && has_primitive(top)
        {
            referenced.insert(top.to_owned());
        }
        for file in self
            .files
            .values()
            .filter(|file| file.language == Language::Lucid && file.role != FileRole::Primitive)
        {
            let parsed = parse_file(&self.db, file.source);
            for instance in parsed
                .syntax_node()
                .descendants()
                .filter_map(lucid_syntax::ast::ModuleInst::cast)
            {
                if let Some(name) = instance.module_name() {
                    let text = name.text();
                    if has_primitive(&text) {
                        referenced.insert(text);
                    }
                }
            }
        }
        referenced
    }

    pub(crate) fn refresh_sv_analysis(&mut self) {
        const SYNTHETIC_LUCID_GLOBALS_FILE_ID: FileId = FileId(u32::MAX - 10);
        const SYNTHETIC_LUCID_STUBS_FILE_ID: FileId = FileId(u32::MAX - 11);

        let desired_top_modules: Vec<String> = self
            .effective_top()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let sv_up_to_date = self.cached_sv_input_revision == Some(self.sv_input_revision);
        let lucid_up_to_date =
            self.cached_lucid_primitives_revision == Some(self.lucid_input_revision);
        let tops_up_to_date = self.cached_sv_top_modules == desired_top_modules;
        if sv_up_to_date && lucid_up_to_date && tops_up_to_date {
            return;
        }

        let headers = self.sv_sources(Language::SystemVerilogHeader);
        let mut user_sources: Vec<SvSource> = Vec::new();
        for file in self.files.values().filter(|file| {
            file.language == Language::SystemVerilog && file.role != FileRole::Primitive
        }) {
            user_sources.push(SvSource {
                file: file.id,
                path: file.path.clone(),
                text: file.text.clone(),
            });
        }
        let has_user_sv = !user_sources.is_empty() || !headers.is_empty();

        let desired_lucid_stubs = if has_user_sv {
            self.sync_lucid_file_lists();
            let sv_defined_modules: HashSet<String> = user_sources
                .iter()
                .flat_map(|source| extract_module_names(&source.path, &source.text))
                .collect();
            lucid_sv::synthesize_sv_stubs(&self.db, self.project, &sv_defined_modules)
        } else {
            lucid_sv::SynthesizedSvStubs::default()
        };

        let primitive_files = self.collect_primitive_files();
        let lucid_refs = self.referenced_lucid_primitives(&primitive_files);
        let stubs_up_to_date = self.cached_lucid_sv_stubs == desired_lucid_stubs;

        if sv_up_to_date && stubs_up_to_date && (!has_user_sv || tops_up_to_date) {
            let mut missing: Vec<String> = lucid_refs
                .iter()
                .filter(|name| !self.cached_loaded_primitives.contains(name.as_str()))
                .cloned()
                .collect();
            self.cached_lucid_primitives_revision = Some(self.lucid_input_revision);
            if missing.is_empty() {
                return;
            }
            missing.sort();
            append_referenced_primitives(&mut self.cached_sv_analysis, &primitive_files, &missing);
            self.cached_loaded_primitives.extend(missing);
            self.sv_analysis_revision = self.sv_analysis_revision.wrapping_add(1);
            return;
        }

        let testbench_ids: HashSet<FileId> = self
            .files
            .values()
            .filter(|file| file.role == FileRole::Test)
            .map(|file| file.id)
            .collect();
        let primitive_ids: HashSet<FileId> = primitive_files.iter().map(|(id, _)| *id).collect();
        let mut loaded_primitives = HashSet::new();

        let mut synthetic_sources = Vec::new();
        let mut synthetic_ids = HashSet::new();
        if let Some(globals_sv) = desired_lucid_stubs.globals_sv.as_ref() {
            synthetic_ids.insert(SYNTHETIC_LUCID_GLOBALS_FILE_ID);
            synthetic_sources.push(SvSource {
                file: SYNTHETIC_LUCID_GLOBALS_FILE_ID,
                path: PathBuf::from("__alchitry_lucid_globals.sv"),
                text: globals_sv.clone(),
            });
        }
        if let Some(modules_sv) = desired_lucid_stubs.modules_sv.as_ref() {
            synthetic_ids.insert(SYNTHETIC_LUCID_STUBS_FILE_ID);
            synthetic_sources.push(SvSource {
                file: SYNTHETIC_LUCID_STUBS_FILE_ID,
                path: PathBuf::from("__alchitry_lucid_stubs.sv"),
                text: modules_sv.clone(),
            });
        }
        let strip_non_user = |analysis: &mut SvAnalysis, excluded: &HashSet<FileId>| {
            if excluded.is_empty() {
                return;
            }
            analysis
                .modules
                .retain(|module| !excluded.contains(&module.file));
            analysis
                .occurrences
                .retain(|occurrence| !excluded.contains(&occurrence.file));
            analysis
                .probe_sites
                .retain(|site| !excluded.contains(&site.file));
            analysis
                .diagnostics
                .retain(|diag| !excluded.contains(&diag.file));
            analysis
                .diagnostic_fixes
                .retain(|fix| !excluded.contains(&fix.file));
        };

        let defines = self.sv_defines.clone();
        let include_dirs = self.resolved_sv_include_dirs();
        let fallback_known_modules = desired_lucid_stubs.fallback_known_modules.clone();

        self.cached_sv_analysis = if primitive_files.is_empty() {
            if !has_user_sv {
                self.sv_lint_cache.clear();
                SvAnalysis::default()
            } else {
                let mut combined_sources = synthetic_sources;
                combined_sources.extend(user_sources);
                let mut analysis = analyze_with_cache(
                    &combined_sources,
                    &headers,
                    &SvOptions {
                        lint: self.lint,
                        known_modules: fallback_known_modules,
                        skip_diagnostics_files: synthetic_ids.clone(),
                        testbench_files: testbench_ids,
                        top_modules: desired_top_modules.clone(),
                        defines,
                        include_dirs,
                    },
                    Some(&mut self.sv_lint_cache),
                );
                strip_non_user(&mut analysis, &synthetic_ids);
                analysis
            }
        } else if !has_user_sv {
            self.sv_lint_cache.clear();
            let mut analysis = SvAnalysis::default();
            let mut names: Vec<String> = lucid_refs.into_iter().collect();
            names.sort();
            append_referenced_primitives(&mut analysis, &primitive_files, &names);
            append_unindexed_primitives(&mut analysis, &primitive_files);
            loaded_primitives.extend(names);
            analysis
        } else {
            let mut base_sources = synthetic_sources;
            base_sources.extend(user_sources);
            let mut user_analysis = analyze_with_cache(
                &base_sources,
                &headers,
                &SvOptions {
                    lint: self.lint,
                    known_modules: fallback_known_modules.clone(),
                    skip_diagnostics_files: synthetic_ids.clone(),
                    testbench_files: testbench_ids.clone(),
                    top_modules: desired_top_modules.clone(),
                    defines: defines.clone(),
                    include_dirs: include_dirs.clone(),
                },
                Some(&mut self.sv_lint_cache),
            );
            strip_non_user(&mut user_analysis, &synthetic_ids);

            let sv_referenced: HashSet<String> = user_analysis
                .occurrences
                .iter()
                .filter_map(|occurrence| match &occurrence.key {
                    SvSymbolKey::Module(name)
                        if primitive_files
                            .iter()
                            .any(|(_, stub)| stub.index.modules.contains_key(name.as_str())) =>
                    {
                        Some(name.clone())
                    }
                    _ => None,
                })
                .collect();
            let mut all_names: Vec<String> = sv_referenced
                .iter()
                .chain(&lucid_refs)
                .cloned()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            all_names.sort();

            let has_unindexed = primitive_files
                .iter()
                .any(|(_, stub)| stub.index.modules.is_empty() && !stub.text.trim().is_empty());

            let mut skip_all = primitive_ids.clone();
            skip_all.extend(&synthetic_ids);

            let mut result = if sv_referenced.is_empty() && !has_unindexed {
                user_analysis
            } else if !has_unindexed {
                let sv_ref_strs: HashSet<&str> = sv_referenced.iter().map(String::as_str).collect();
                let sliced = slice_primitive_files(&primitive_files, &sv_ref_strs);
                let mut combined_sources = base_sources;
                combined_sources.extend(sliced);
                let mut combined = analyze_with_cache(
                    &combined_sources,
                    &headers,
                    &SvOptions {
                        lint: self.lint,
                        known_modules: fallback_known_modules,
                        skip_diagnostics_files: skip_all.clone(),
                        testbench_files: testbench_ids,
                        top_modules: desired_top_modules.clone(),
                        defines,
                        include_dirs,
                    },
                    Some(&mut self.sv_lint_cache),
                );
                strip_non_user(&mut combined, &skip_all);
                combined
            } else {
                let mut all_sources = base_sources;
                all_sources.extend(primitive_files.iter().map(|(file, stub)| SvSource {
                    file: *file,
                    path: stub.path.clone(),
                    text: stub.text.clone(),
                }));
                let mut combined = analyze_with_cache(
                    &all_sources,
                    &headers,
                    &SvOptions {
                        lint: self.lint,
                        known_modules: fallback_known_modules,
                        skip_diagnostics_files: skip_all.clone(),
                        testbench_files: testbench_ids,
                        top_modules: desired_top_modules.clone(),
                        defines,
                        include_dirs,
                    },
                    Some(&mut self.sv_lint_cache),
                );
                strip_non_user(&mut combined, &skip_all);
                append_unindexed_primitives(&mut combined, &primitive_files);
                combined
            };
            append_referenced_primitives(&mut result, &primitive_files, &all_names);
            loaded_primitives.extend(all_names);
            result
        };
        self.cached_loaded_primitives = loaded_primitives;
        self.cached_lucid_sv_stubs = desired_lucid_stubs;
        self.cached_sv_top_modules = desired_top_modules;
        self.cached_sv_input_revision = Some(self.sv_input_revision);
        self.cached_lucid_primitives_revision = Some(self.lucid_input_revision);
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
        let key = {
            let occurrences = self.ensure_symbols();
            find_occurrence_at(occurrences, file, offset)?.key.clone()
        };
        if let crate::SymbolKey::Include(target_file) = key {
            let target = self.file(target_file)?;
            return Some(SymbolOccurrence {
                file: target_file,
                range: TextRange::empty(TextSize::from(0)),
                key,
                decl: true,
                language: target.language,
            });
        }
        self.ensure_symbols()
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
            if matches!(key, crate::SymbolKey::Include(_)) {
                return Err("include directives cannot be renamed".to_owned());
            }
            if matches!(key, crate::SymbolKey::SvMacro(_, _)) {
                return Err("preprocessor macros cannot be renamed".to_owned());
            }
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
            crate::SymbolKey::Package(_) => "package",
            crate::SymbolKey::Interface(_) => "interface",
            crate::SymbolKey::Class(_, _) => "class",
            crate::SymbolKey::Port(_, _) => "port",
            crate::SymbolKey::Param(_, _) => "parameter",
            crate::SymbolKey::Global(_, _) => "global symbol",
            crate::SymbolKey::GlobalEnumVariant(_, _, _) => "enum variant",
            crate::SymbolKey::LocalStructMember(_, _)
            | crate::SymbolKey::GlobalStructMember(_, _, _)
            | crate::SymbolKey::SvField(_, _) => "struct member",
            crate::SymbolKey::SvLocal(_, _, kind) => kind.label(),
            crate::SymbolKey::SvMacro(_, _) => "macro",
            crate::SymbolKey::Include(_) => "header",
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
        if matches!(key, crate::SymbolKey::Include(_)) {
            return Err("include directives cannot be renamed".to_owned());
        }
        if matches!(key, crate::SymbolKey::SvMacro(_, _)) {
            return Err("preprocessor macros cannot be renamed".to_owned());
        }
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
        self.format_with_options(file, None)
    }

    pub fn format_with_options(
        &self,
        file: FileId,
        sv_options: Option<SvFormatOptions>,
    ) -> Result<String, String> {
        let source = self
            .file(file)
            .ok_or_else(|| "file is not in this workspace".to_owned())?;
        match source.language {
            Language::Lucid => Ok(format_lucid(&source.text)),
            Language::SystemVerilog | Language::SystemVerilogHeader => {
                sv_adapter::format_with_options(
                    &source.path,
                    &source.text,
                    sv_options.unwrap_or_default(),
                )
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
    let localparam_names: HashSet<&str> = module
        .params
        .iter()
        .filter(|parameter| parameter.local)
        .map(|parameter| parameter.name.as_str())
        .collect();
    ModuleInterface {
        name: module.name.clone(),
        params: module
            .params
            .iter()
            .filter(|parameter| !parameter.local)
            .map(|parameter| ParamInfo {
                name: parameter.name.clone(),
                has_default: parameter.has_default,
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
            .map(|port| {
                let sv_dims_default_only = port.param_dependent
                    && (port.dims_depend_on_local
                        || port.dims.is_empty()
                        || exprs_use_any_ident(&port.dims, &localparam_names)
                        || exprs_use_any_ident(&port.unpacked_ranges, &localparam_names));
                let sv_dims = if port.param_dependent {
                    if !sv_dims_default_only {
                        Some(port.dims.clone())
                    } else {
                        let concrete = sv_type_concrete_dims(&port.ty);
                        (!concrete.is_empty()).then_some(concrete)
                    }
                } else {
                    None
                };
                let sv_unpacked_dims = if sv_dims_default_only
                    || exprs_use_any_ident(&port.unpacked_ranges, &localparam_names)
                {
                    sv_type_unpacked_ranges(&port.ty)
                } else {
                    port.unpacked_ranges.clone()
                };
                PortInfo {
                    name: port.name.clone(),
                    direction: match port.direction {
                        SvDirection::Input => Direction::Input,
                        SvDirection::Output => Direction::Output,
                        SvDirection::InOut | SvDirection::Ref | SvDirection::Unspecified => {
                            Direction::InOut
                        }
                    },
                    signed: port.signed,
                    width: if port.param_dependent {
                        unknown_width(&port.ty)
                    } else {
                        concrete_width(&port.ty)
                    },
                    sv_dims,
                    sv_unpacked_dims,
                    sv_dims_default_only,
                }
            })
            .collect(),
    }
}

fn exprs_use_any_ident(exprs: &[String], idents: &HashSet<&str>) -> bool {
    if idents.is_empty() {
        return false;
    }
    exprs.iter().any(|expr| {
        let bytes = expr.as_bytes();
        let mut idx = 0;
        while idx < bytes.len() {
            if bytes[idx].is_ascii_alphabetic() || bytes[idx] == b'_' {
                let start = idx;
                while idx < bytes.len()
                    && (bytes[idx].is_ascii_alphanumeric() || bytes[idx] == b'_')
                {
                    idx += 1;
                }
                if idents.contains(&expr[start..idx]) {
                    return true;
                }
            } else {
                idx += 1;
            }
        }
        false
    })
}

fn sv_type_concrete_dims(ty: &SvType) -> Vec<String> {
    let mut dims = Vec::new();
    let mut current = ty;
    loop {
        match current {
            SvType::Array { size, element, .. } => {
                dims.push(size.to_string());
                current = element;
            }
            SvType::Bits { width, range } => {
                if *width > 1 || range.is_some() {
                    dims.push(width.to_string());
                }
                break;
            }
            SvType::Struct { width, .. } => {
                if *width > 1 {
                    dims.push(width.to_string());
                }
                break;
            }
            SvType::Unknown => break,
        }
    }
    dims
}

fn sv_type_unpacked_ranges(ty: &SvType) -> Vec<String> {
    let mut ranges = Vec::new();
    let mut current = ty;
    while let SvType::Array {
        range,
        packed: false,
        element,
        ..
    } = current
    {
        ranges.push(format!("[{}:{}]", range.left, range.right));
        current = element;
    }
    ranges
}

fn sv_module_to_sim_interface(module: &SvModule) -> (ModuleInterface, Vec<StructType>) {
    let mut structs = Vec::new();
    let params = module
        .params
        .iter()
        .filter(|parameter| !parameter.local)
        .map(|parameter| ParamInfo {
            name: parameter.name.clone(),
            has_default: parameter.has_default,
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
        .collect();
    let ports = module
        .ports
        .iter()
        .map(|port| PortInfo {
            name: port.name.clone(),
            direction: match port.direction {
                SvDirection::Input => Direction::Input,
                SvDirection::Output => Direction::Output,
                SvDirection::InOut | SvDirection::Ref | SvDirection::Unspecified => {
                    Direction::InOut
                }
            },
            signed: port.signed,
            width: sv_type_to_sim_width(&port.ty, &mut structs),
            sv_dims: None,
            sv_unpacked_dims: port.unpacked_ranges.clone(),
            sv_dims_default_only: false,
        })
        .collect();
    (
        ModuleInterface {
            name: module.name.clone(),
            params,
            ports,
        },
        structs,
    )
}

fn sv_type_to_sim_width(ty: &SvType, structs: &mut Vec<StructType>) -> Width {
    match ty {
        SvType::Bits { width, .. } => Width::Bits(*width),
        SvType::Array { size, element, .. } => {
            Width::Array(*size, Box::new(sv_type_to_sim_width(element, structs)))
        }
        SvType::Struct { name, members, .. } => {
            let member_list = members
                .iter()
                .map(|(member_name, member_ty)| StructMember {
                    name: member_name.clone(),
                    width: sv_type_to_sim_width(member_ty, structs),
                    signed: false,
                    scalar: None,
                })
                .collect();
            let id = structs.len() as u32;
            structs.push(StructType {
                id,
                name: name.clone().unwrap_or_else(|| format!("sv_struct_{id}")),
                members: member_list,
            });
            Width::Struct(id)
        }
        SvType::Unknown => Width::Unknown,
    }
}

fn concrete_width(ty: &SvType) -> Width {
    match ty {
        SvType::Bits { width, .. } | SvType::Struct { width, .. } => Width::Bits(*width),
        SvType::Array { size, element, .. } => {
            Width::Array(*size, Box::new(concrete_width(element)))
        }
        SvType::Unknown => Width::Unknown,
    }
}

fn unknown_width(ty: &SvType) -> Width {
    match ty {
        SvType::Bits { .. } | SvType::Struct { .. } | SvType::Unknown => Width::UnknownBits,
        SvType::Array { element, .. } => Width::UnknownArray(Box::new(concrete_width(element))),
    }
}

pub(crate) fn sv_bits_to_lucid_param(value: &SvBits) -> Value {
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

pub(crate) fn lucid_value_to_sv_literal(value: &Value) -> Option<String> {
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

struct CachedPrimitiveStubFile {
    path: PathBuf,
    text: String,
    index: PrimitiveStubIndex,
    parsed_modules: Mutex<HashMap<String, Arc<SvAnalysis>>>,
    full_analysis: OnceLock<Arc<SvAnalysis>>,
}

impl CachedPrimitiveStubFile {
    fn module_analysis(&self, name: &str) -> Option<Arc<SvAnalysis>> {
        if let Some(existing) = self
            .parsed_modules
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
            .cloned()
        {
            return Some(existing);
        }
        let range = self.index.modules.get(name)?;
        let mut snippet = String::with_capacity(self.index.preamble.len() + 1 + range.len());
        snippet.push_str(&self.text[self.index.preamble.clone()]);
        snippet.push('\n');
        let snippet_module_start = snippet.len();
        snippet.push_str(&self.text[range.clone()]);

        let canonical = SvSource {
            file: FileId(0),
            path: self.path.clone(),
            text: snippet,
        };
        let mut analysis = analyze(
            &[canonical],
            &[],
            &SvOptions {
                lint: false,
                skip_diagnostics_files: HashSet::from([FileId(0)]),
                ..SvOptions::default()
            },
        );
        for module in &mut analysis.modules {
            module.name_range =
                shift_text_range(module.name_range, snippet_module_start, range.start);
        }
        for occurrence in &mut analysis.occurrences {
            occurrence.range =
                shift_text_range(occurrence.range, snippet_module_start, range.start);
            match &mut occurrence.key {
                SvSymbolKey::Local(_, local_range, _)
                | SvSymbolKey::Class(_, local_range)
                | SvSymbolKey::Field(_, local_range)
                | SvSymbolKey::Macro(_, local_range) => {
                    *local_range =
                        shift_text_range(*local_range, snippet_module_start, range.start);
                }
                _ => {}
            }
        }
        let arc = Arc::new(analysis);
        let mut guard = self
            .parsed_modules
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Some(Arc::clone(
            guard
                .entry(name.to_owned())
                .or_insert_with(|| Arc::clone(&arc)),
        ))
    }

    fn full_analysis(&self) -> Arc<SvAnalysis> {
        Arc::clone(self.full_analysis.get_or_init(|| {
            let canonical = SvSource {
                file: FileId(0),
                path: self.path.clone(),
                text: self.text.clone(),
            };
            Arc::new(analyze(
                &[canonical],
                &[],
                &SvOptions {
                    lint: false,
                    skip_diagnostics_files: HashSet::from([FileId(0)]),
                    ..SvOptions::default()
                },
            ))
        }))
    }
}

fn shift_text_range(
    range: TextRange,
    snippet_module_start: usize,
    orig_module_start: usize,
) -> TextRange {
    let start = u32::from(range.start()) as usize;
    let end = u32::from(range.end()) as usize;
    if start < snippet_module_start {
        return range;
    }
    let new_start = orig_module_start + (start - snippet_module_start);
    let new_end = orig_module_start + (end - snippet_module_start);
    TextRange::new(
        TextSize::from(new_start as u32),
        TextSize::from(new_end as u32),
    )
}

/// Warms the process-wide primitive stub index cache for the bundled FPGA
/// families. Safe to call from a background thread at startup.
pub fn warm_primitive_sv_cache() {
    let library = ComponentLibrary::default();
    for family in [FpgaFamily::Artix7, FpgaFamily::Ice40] {
        for stub in library.primitive_stubs(Some(family)) {
            let _ = cached_primitive_stub_file(Path::new(&stub.path), stub.text.as_str());
        }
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

fn cached_primitive_stub_file(path: &Path, text: &str) -> Arc<CachedPrimitiveStubFile> {
    static CACHE: LazyLock<Mutex<Vec<Arc<CachedPrimitiveStubFile>>>> =
        LazyLock::new(|| Mutex::new(Vec::new()));

    {
        let guard = CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = guard
            .iter()
            .find(|entry| entry.path.as_path() == path && entry.text.as_str() == text)
        {
            return Arc::clone(existing);
        }
    }

    let entry = Arc::new(CachedPrimitiveStubFile {
        path: path.to_path_buf(),
        text: text.to_owned(),
        index: index_primitive_stub(text),
        parsed_modules: Mutex::new(HashMap::new()),
        full_analysis: OnceLock::new(),
    });

    let mut guard = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = guard
        .iter()
        .find(|item| item.path.as_path() == path && item.text.as_str() == text)
    {
        return Arc::clone(existing);
    }
    guard.push(Arc::clone(&entry));
    entry
}

fn slice_primitive_files(
    primitive_files: &[(FileId, Arc<CachedPrimitiveStubFile>)],
    referenced: &HashSet<&str>,
) -> Vec<SvSource> {
    let mut sliced = Vec::new();
    for (file, stub) in primitive_files {
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for &name in referenced {
            if let Some(range) = stub.index.modules.get(name) {
                ranges.push(range.clone());
            }
        }
        if ranges.is_empty() {
            continue;
        }
        ranges.sort_by_key(|range| range.start);
        let capacity =
            stub.index.preamble.len() + ranges.iter().map(|range| range.len() + 1).sum::<usize>();
        let mut snippet = String::with_capacity(capacity);
        snippet.push_str(&stub.text[stub.index.preamble.clone()]);
        for range in ranges {
            snippet.push('\n');
            snippet.push_str(&stub.text[range]);
        }
        sliced.push(SvSource {
            file: *file,
            path: stub.path.clone(),
            text: snippet,
        });
    }
    sliced
}

fn append_remapped_single_file(target: &mut SvAnalysis, analysis: &SvAnalysis, file_id: FileId) {
    for module in &analysis.modules {
        let mut remapped = module.clone();
        remapped.file = file_id;
        target.modules.push(remapped);
    }
    for occurrence in &analysis.occurrences {
        let mut remapped = occurrence.clone();
        remapped.file = file_id;
        match &mut remapped.key {
            SvSymbolKey::Local(file, _, _)
            | SvSymbolKey::Class(file, _)
            | SvSymbolKey::Field(file, _)
            | SvSymbolKey::Macro(file, _)
            | SvSymbolKey::Include(file) => {
                *file = file_id;
            }
            _ => {}
        }
        target.occurrences.push(remapped);
    }
}

fn append_referenced_primitives(
    target: &mut SvAnalysis,
    primitive_files: &[(FileId, Arc<CachedPrimitiveStubFile>)],
    names: &[String],
) {
    for name in names {
        for (file_id, stub) in primitive_files {
            if let Some(analysis) = stub.module_analysis(name) {
                append_remapped_single_file(target, &analysis, *file_id);
            }
        }
    }
}

fn append_unindexed_primitives(
    target: &mut SvAnalysis,
    primitive_files: &[(FileId, Arc<CachedPrimitiveStubFile>)],
) {
    for (file_id, stub) in primitive_files {
        if stub.index.modules.is_empty() && !stub.text.trim().is_empty() {
            let analysis = stub.full_analysis();
            append_remapped_single_file(target, &analysis, *file_id);
        }
    }
}

fn convert_sv_timing_shape(shape: sv_adapter::SvTimingShape) -> lucid_sv::SignalShape {
    match shape {
        sv_adapter::SvTimingShape::Bits { width } => lucid_sv::SignalShape::Bits { width },
        sv_adapter::SvTimingShape::Array { len, elem } => lucid_sv::SignalShape::Array {
            len,
            elem: Box::new(convert_sv_timing_shape(*elem)),
        },
        sv_adapter::SvTimingShape::Struct { fields } => lucid_sv::SignalShape::Struct {
            fields: fields
                .into_iter()
                .map(|field| lucid_sv::StructFieldShape {
                    name: field.name,
                    shape: convert_sv_timing_shape(field.shape),
                })
                .collect(),
        },
    }
}

fn convert_sv_cdc_endpoint(ep: sv_adapter::SvCdcEndpoint) -> lucid_sv::TimingEndpoint {
    match ep.kind {
        sv_adapter::SvCdcEndpointKind::Register => lucid_sv::TimingEndpoint::Register {
            sv_name: ep.name,
            indices: ep.indices,
        },
        sv_adapter::SvCdcEndpointKind::Port => lucid_sv::TimingEndpoint::Port {
            sv_name: ep.name,
            indices: ep.indices,
        },
        sv_adapter::SvCdcEndpointKind::Instance => lucid_sv::TimingEndpoint::Instance {
            sv_name: ep.name,
            indices: ep.indices,
        },
    }
}

fn convert_sv_cdc_constraint(
    constraint: sv_adapter::SvCdcConstraint,
) -> lucid_sv::ModuleTimingConstraint {
    match constraint {
        sv_adapter::SvCdcConstraint::AsyncReg { endpoint } => {
            lucid_sv::ModuleTimingConstraint::AsyncReg {
                endpoint: convert_sv_cdc_endpoint(endpoint),
            }
        }
        sv_adapter::SvCdcConstraint::CdcMaxDelay { from, to, max_ps } => {
            lucid_sv::ModuleTimingConstraint::CdcMaxDelay {
                from: convert_sv_cdc_endpoint(from),
                to: convert_sv_cdc_endpoint(to),
                max_ps,
            }
        }
        sv_adapter::SvCdcConstraint::FalsePath { from, to } => {
            lucid_sv::ModuleTimingConstraint::FalsePath {
                from: convert_sv_cdc_endpoint(from),
                to: convert_sv_cdc_endpoint(to),
            }
        }
        sv_adapter::SvCdcConstraint::FalsePathEndpoint { endpoint } => {
            lucid_sv::ModuleTimingConstraint::FalsePathEndpoint {
                endpoint: convert_sv_cdc_endpoint(endpoint),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FileRole, Language, Workspace};

    #[test]
    fn hls_clock_period_falls_back_to_native_xdc_and_sdc_constraints() {
        let mut ws = Workspace::new_empty();
        ws.set_board(Some(super::Board::Au));
        ws.upsert_file(
            "constraint/clocks.xdc",
            "create_clock -name sys_clk -period 12.5 [get_ports {clk}]\n\
             create_clock -name fast_clk -period 8.0 [get_ports {clk_fast}]\n",
            FileRole::Source,
        )
        .unwrap();
        assert_eq!(ws.hls_clock_period_ns(), Some(8.0));

        // ACF clock takes precedence when present.
        ws.upsert_file(
            "constraint/board.acf",
            "STANDARD(LVCMOS33) {\n    pin clk CLOCK FREQUENCY(100MHz)\n}\n",
            FileRole::Source,
        )
        .unwrap();
        assert_eq!(ws.hls_clock_period_ns(), Some(10.0));
    }

    #[test]
    fn sv_timing_name_map_resolves_subdirectory_source_includes() {
        let mut ws = Workspace::new_empty();
        ws.upsert_file(
            "source/inc/defs.svh",
            "`define DATA_W 12\n",
            FileRole::Source,
        )
        .unwrap();
        ws.upsert_file(
            "source/rtl/top.sv",
            "`include \"inc/defs.svh\"\nmodule top(input logic clk, output logic [`DATA_W-1:0] q);\n  always_ff @(posedge clk) q <= q + 1;\nendmodule\n",
            FileRole::Source,
        )
        .unwrap();
        ws.set_top(Some("top".to_owned()));

        let mods = ws.sv_timing_name_map_modules();
        let top = mods
            .iter()
            .find(|m| m.sv_module == "top")
            .expect("top sv module");
        let q = top
            .signals
            .iter()
            .find(|s| s.sv_name == "q")
            .expect("q signal");
        assert_eq!(q.shape, Some(lucid_sv::SignalShape::Bits { width: 12 }));
        assert_eq!(q.dims, vec![12]);
    }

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
        first.refresh_sv_analysis();
        assert!(
            first.cached_sv_analysis.modules.is_empty(),
            "unreferenced primitives should not be eagerly parsed"
        );
        first
            .upsert_file(
                "source/top.luc",
                "module top (input i, output p, output n) {\n    OBUFDS u_buf(.I(i))\n    always { p = u_buf.O; n = u_buf.OB }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        let first_stub_id = first
            .files()
            .find(|file| file.role == FileRole::Primitive)
            .unwrap()
            .id;
        first.refresh_sv_analysis();
        assert_eq!(first.cached_sv_analysis.modules.len(), 1);
        assert_eq!(first.cached_sv_analysis.modules[0].name, "OBUFDS");
        assert_eq!(first.cached_sv_analysis.modules[0].file, first_stub_id);

        let mut second = Workspace::new_empty();
        // Insert a Lucid file first so the primitive stub gets a different FileId.
        second
            .upsert_file(
                "source/top.luc",
                "module top (input i, output p, output n) {\n    OBUFDS u_buf(.I(i))\n    always { p = u_buf.O; n = u_buf.OB }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        second.set_board(Some(Board::Au));
        let second_stub_id = second
            .files()
            .find(|file| file.role == FileRole::Primitive)
            .unwrap()
            .id;
        assert_ne!(first_stub_id, second_stub_id);
        second.refresh_sv_analysis();
        assert_eq!(second.cached_sv_analysis.modules.len(), 1);
        assert_eq!(second.cached_sv_analysis.modules[0].name, "OBUFDS");
        assert_eq!(second.cached_sv_analysis.modules[0].file, second_stub_id);
        assert_eq!(
            second.cached_sv_analysis.modules[0].name_range,
            first.cached_sv_analysis.modules[0].name_range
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

        // Compare sliced analysis against full-file analysis on iCE40 stubs (fast).
        let mut cu_ws = Workspace::new_empty();
        cu_ws.set_board(Some(super::Board::Cu));
        let cu_sv = cu_ws
            .upsert_file(
                "rtl/io_buf.sv",
                "module io_buf(inout wire pad, input logic out_v, output logic in_v);\n    SB_IO u_io(.PACKAGE_PIN(pad), .D_OUT_0(out_v), .D_IN_0(in_v));\n    SB_IO u_bad(.PACKAGE_PIN(pad), .NO_SUCH_PORT(out_v));\nendmodule\n",
                FileRole::Source,
            )
            .unwrap();
        cu_ws.refresh_sv_analysis();

        let all_sources: Vec<SvSource> = cu_ws
            .files()
            .filter(|file| file.language == Language::SystemVerilog)
            .map(|file| SvSource {
                file: file.id,
                path: file.path.clone(),
                text: file.text.clone(),
            })
            .collect();
        let primitive_ids: HashSet<_> = cu_ws
            .files()
            .filter(|file| file.role == FileRole::Primitive)
            .map(|file| file.id)
            .collect();
        let full = analyze(
            &all_sources,
            &[],
            &SvOptions {
                lint: true,
                skip_diagnostics_files: primitive_ids,
                ..SvOptions::default()
            },
        );

        let sliced = &cu_ws.cached_sv_analysis;
        assert_eq!(sliced.diagnostics, full.diagnostics);
        assert!(
            sliced
                .diagnostics
                .iter()
                .any(|diag| diag.file == cu_sv && diag.message.contains("NO_SUCH_PORT"))
        );
        assert!(
            sliced
                .diagnostics
                .iter()
                .all(|diag| diag.code != "unknown-definition")
        );
        let full_sb_io = full
            .modules
            .iter()
            .find(|m| m.name == "SB_IO")
            .expect("SB_IO in full analysis");
        let sliced_sb_io = sliced
            .modules
            .iter()
            .find(|m| m.name == "SB_IO")
            .expect("SB_IO in sliced analysis");
        assert_eq!(sliced_sb_io, full_sb_io);
        let full_user_occ: Vec<_> = full
            .occurrences
            .iter()
            .filter(|o| o.file == cu_sv)
            .collect();
        let sliced_user_occ: Vec<_> = sliced
            .occurrences
            .iter()
            .filter(|o| o.file == cu_sv)
            .collect();
        assert_eq!(sliced_user_occ, full_user_occ);

        // Also verify Xilinx 7-series sliced analysis and exact name_range offset into stubs.v.
        let mut au_ws = Workspace::new_empty();
        au_ws.set_board(Some(super::Board::Au));
        let au_sv = au_ws
            .upsert_file(
                "rtl/diff_out.sv",
                "module diff_out(input logic i, output logic p, output logic n);\n    OBUFDS u_buf(.I(i), .O(p), .OB(n));\n    OBUFDS u_bad(.I(i), .NO_SUCH_PORT(p));\nendmodule\n",
                FileRole::Source,
            )
            .unwrap();
        au_ws.refresh_sv_analysis();
        let au_stub = au_ws
            .files()
            .find(|file| file.role == FileRole::Primitive)
            .unwrap();
        let obufds = au_ws
            .cached_sv_analysis
            .modules
            .iter()
            .find(|m| m.name == "OBUFDS")
            .expect("OBUFDS in sliced Au analysis");
        let range = usize::from(obufds.name_range.start())..usize::from(obufds.name_range.end());
        assert_eq!(&au_stub.text[range], "OBUFDS");
        assert!(
            au_ws
                .cached_sv_analysis
                .diagnostics
                .iter()
                .any(|diag| diag.file == au_sv && diag.message.contains("NO_SUCH_PORT"))
        );
        assert!(
            au_ws
                .cached_sv_analysis
                .diagnostics
                .iter()
                .all(|diag| diag.code != "unknown-definition")
        );
    }

    #[test]
    fn sv_completion_and_hover_reuse_per_revision_caches_across_multi_file_workspace() {
        let mut ws = Workspace::new_empty();
        // Populate 8 background package/interface files plus an active top module.
        for idx in 0..8 {
            let pkg_src = format!(
                "package util_pkg_{idx};\n    localparam int CONST_{idx} = {idx};\nendpackage\n"
            );
            ws.upsert_file(
                format!("source/util_pkg_{idx}.sv"),
                pkg_src,
                FileRole::Source,
            )
            .unwrap();
        }
        let top_v1 = r#"module top #(parameter int W = 8) (
    input logic clk,
    output logic [W-1:0] out_bus
);
    logic [W-1:0] alpha_sig;
    logic signed [15:0] beta_sig;
    assign out_bus = alpha_sig + beta_sig[W-1:0];
endmodule
"#;
        let top_file = ws
            .upsert_file("source/top.sv", top_v1, FileRole::Source)
            .unwrap();

        // 1. First completion populates the incremental index (all 9 files missed once).
        let pos_pkg = top_v1.find("alpha_sig").unwrap() + 3;
        let _ = ws.completions(top_file, text_size::TextSize::from(pos_pkg as u32));
        let (hits_1, misses_1) = ws.cached_sv_completion_index.stats();
        assert_eq!(hits_1, 0);
        assert_eq!(misses_1, 9);

        // 2. Repeated completions at the same revision must not re-sync or re-index any file.
        for _ in 0..5 {
            let _ = ws.completions(top_file, text_size::TextSize::from(pos_pkg as u32));
        }
        assert_eq!(ws.cached_sv_completion_index.stats(), (0, 9));

        // 3. Editing only top.sv must hit cache for all 8 unchanged packages and miss only top.sv!
        let top_v2 = top_v1.replace("W = 8", "W = 12");
        ws.upsert_file("source/top.sv", &top_v2, FileRole::Source)
            .unwrap();
        let pos_pkg_v2 = top_v2.find("alpha_sig").unwrap() + 3;
        let _ = ws.completions(top_file, text_size::TextSize::from(pos_pkg_v2 as u32));
        let (hits_2, misses_2) = ws.cached_sv_completion_index.stats();
        assert_eq!(hits_2, 8, "all 8 unchanged files must be cache hits");
        assert_eq!(misses_2, 10, "only the 1 edited file should be re-indexed");

        // 4. Hovering a parameter reference must build 0 elaboration sessions.
        let param_ref_off = top_v2.rfind("W-1").unwrap();
        let param_hover = ws
            .hover(top_file, text_size::TextSize::from(param_ref_off as u32))
            .expect("parameter hover");
        assert!(param_hover.declaration.is_some());
        assert_eq!(ws.sv_elab_session_builds, 0);

        // 5. Hovering multiple net/variable references at the same revision builds ONE session total!
        let alpha_off = top_v2.rfind("alpha_sig").unwrap();
        let beta_off = top_v2.rfind("beta_sig").unwrap();
        let alpha_hover = ws
            .hover(top_file, text_size::TextSize::from(alpha_off as u32))
            .expect("alpha_sig hover");
        assert_eq!(
            alpha_hover
                .declaration
                .as_ref()
                .and_then(|d| d.detail.as_deref()),
            Some("12-bit unsigned (logic)")
        );
        assert_eq!(ws.sv_elab_session_builds, 1);

        let beta_hover = ws
            .hover(top_file, text_size::TextSize::from(beta_off as u32))
            .expect("beta_sig hover");
        assert_eq!(
            beta_hover
                .declaration
                .as_ref()
                .and_then(|d| d.detail.as_deref()),
            Some("16-bit signed (logic)")
        );
        assert_eq!(
            ws.sv_elab_session_builds, 1,
            "second variable hover must reuse cached SvElaborationSession"
        );

        // 6. Editing top.sv invalidates the cached session and picks up the new width.
        let top_v3 = top_v2.replace("W = 12", "W = 20");
        ws.upsert_file("source/top.sv", &top_v3, FileRole::Source)
            .unwrap();
        let alpha_off_v3 = top_v3.rfind("alpha_sig").unwrap();
        let alpha_hover_v3 = ws
            .hover(top_file, text_size::TextSize::from(alpha_off_v3 as u32))
            .expect("alpha_sig v3 hover");
        assert_eq!(
            alpha_hover_v3
                .declaration
                .as_ref()
                .and_then(|d| d.detail.as_deref()),
            Some("20-bit unsigned (logic)")
        );
        assert_eq!(ws.sv_elab_session_builds, 2);
    }
}
