mod code_actions;
mod completion;
mod discover;
mod editor;
mod hover;
mod instrument;
mod library;
mod probe;
mod signals;
mod structure;
mod waveform;

pub use code_actions::{
    SvCaseEditInfo, SvCodeActionFacts, SvDeclRemovalInfo, SvDeclRemovalKind, SvInstanceEditInfo,
    SvModuleScopeInfo, extract_sv_code_action_facts, sv_always_comb_replacement_range,
    sv_attribute_anchor_offset,
};
pub use completion::{
    SvCompletionContext, SvCompletionIndex, SvCompletionItem, SvCompletionKind,
    SvExternalModuleCompletion, sv_completions, sv_completions_with_index,
};
pub use discover::{
    LucidStubParam, LucidStubSpec, REQUIRED_PARAM_SENTINEL, SvLucidInstantiation, SvRootOverride,
    discover_lucid_instantiations, discover_lucid_instantiations_with_config,
};
pub use editor::{
    SvBracketKind, SvBracketToken, SvHighlightToken, sv_bracket_tokens, sv_fold_ranges,
    sv_highlight_tokens,
};
pub use hover::{
    SvHoverDeclaration, format_sv_declaration_hover, format_sv_declaration_hover_with_session,
    sv_attribute_at_offset,
};
pub use instrument::{
    StagedSvFile, SvInstrumentPlanSpec, SvInstrumentationPlan, SvResolvedSignal, SvTapRequest,
    SvTopGlueContext, apply_sv_instrumentation, plan_sv_instrumentation,
};
pub use library::{
    SvComponentDeps, SvComponentParam, SvComponentPort, SvComponentPortDirection,
    SvComponentSignature, extract_sv_component_deps, extract_sv_component_signature,
};
pub use probe::{SvLocalProbeKind, SvProbeHit, SvProbeSite, resolve_sv_probe_at_offset};
pub use signals::{
    SvElaboratedChild, SvElaboratedModule, SvElaborationSession, SvSignalInfo, SvSignalKind,
    extract_sv_module_signals,
};
pub use structure::{
    SvCdcConstraint, SvCdcEndpoint, SvCdcEndpointKind, SvInstanceSummary, SvModuleSummary,
    SvModuleTimingInfo, SvTimingInstance, SvTimingShape, SvTimingSignal, SvTimingStructField,
    extract_module_summaries, extract_sv_timing_info, order_sv_source_paths, order_sv_sources,
    verilog_file_uses_sv_constructs,
};
pub use waveform::{
    SvParamOverride, SvWaveformDecl, SvWaveformEnum, SvWaveformInstance, SvWaveformModuleInfo,
    extract_dumpfile_path, extract_dumpfile_path_with_config, extract_sv_instance_param_overrides,
    extract_sv_waveform_index, has_dump_calls, has_dump_calls_with_config,
};

/// Returns all module names declared in `text` via `astli` syntax parsing.
pub fn extract_module_names(path: &Path, text: &str) -> Vec<String> {
    extract_module_summaries(path, text)
        .into_iter()
        .map(|m| m.name)
        .collect()
}

use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::Arc,
};

use alchitry_diagnostics::{Diagnostic, FileId, Label, Origin, Severity, sort_and_dedup};
use astli::{
    lint::{Config, Level, Linter, Waivers, lint},
    parse::{SyntaxTree, parse_expanded},
    preproc::{Build, Session},
    sema::{
        Bit, BodyId, Built, Design, Dim, Elaboration, ExprId, Hierarchy, Hir, Member, Packed,
        ParameterValue, PortEntry, Resolution, ScopeKind, Shape, SiteKind, Sites, SymbolKind,
        SymbolRef, Ty, Type, TypeKind, Value,
    },
    syntax::SyntaxKind,
    text::{
        Diagnostic as AstDiagnostic, Disk, Origins, Reader, Severity as AstSeverity, Span, clean,
    },
};
use text_size::{TextRange, TextSize};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvSource {
    pub file: FileId,
    pub path: PathBuf,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvOptions {
    pub lint: bool,
    pub known_modules: Vec<String>,
    pub skip_diagnostics_files: HashSet<FileId>,
    pub testbench_files: HashSet<FileId>,
    pub top_modules: Vec<String>,
    pub defines: Vec<(String, String)>,
    pub include_dirs: Vec<PathBuf>,
}

impl Default for SvOptions {
    fn default() -> Self {
        Self {
            lint: true,
            known_modules: Vec::new(),
            skip_diagnostics_files: HashSet::new(),
            testbench_files: HashSet::new(),
            top_modules: Vec::new(),
            defines: Vec::new(),
            include_dirs: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvTextEdit {
    pub file: FileId,
    pub range: TextRange,
    pub replacement: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvDiagnosticFix {
    pub code: &'static str,
    pub file: FileId,
    pub range: TextRange,
    pub message: String,
    pub edits: Vec<SvTextEdit>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SvAnalysis {
    pub diagnostics: Vec<Diagnostic>,
    pub diagnostic_fixes: Vec<SvDiagnosticFix>,
    pub modules: Vec<SvModule>,
    pub occurrences: Vec<SvOccurrence>,
    pub probe_sites: Vec<SvProbeSite>,
}

/// Classification of a local SystemVerilog declaration for hover and rename UI labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SvLocalKind {
    Net,
    Variable,
    Parameter,
    Typedef,
    Struct,
    Enum,
    EnumVariant,
    Instance,
    Function,
    Task,
    Genvar,
    Modport,
    Block,
    Other,
}

impl SvLocalKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Net => "net",
            Self::Variable => "variable",
            Self::Parameter => "parameter",
            Self::Typedef => "typedef",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::EnumVariant => "enum variant",
            Self::Instance => "instance",
            Self::Function => "function",
            Self::Task => "task",
            Self::Genvar => "genvar",
            Self::Modport => "modport",
            Self::Block => "block",
            Self::Other => "symbol",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SvSymbolKey {
    Module(String),
    Package(String),
    Interface(String),
    Class(FileId, TextRange),
    Port(String, String),
    Param(String, String),
    Local(FileId, TextRange, SvLocalKind),
    Field(FileId, TextRange),
    Macro(FileId, TextRange),
    Include(FileId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvOccurrence {
    pub file: FileId,
    pub range: TextRange,
    pub key: SvSymbolKey,
    pub decl: bool,
}

/// Content-hash-keyed cache of per-file CST waivers and tree-layer lint results
/// so single-file edits avoid reparsing unchanged files during linting.
#[derive(Clone, Debug, Default)]
pub struct SvLintCache {
    entries: HashMap<PathBuf, CachedSvTreeLint>,
    hits: usize,
    misses: usize,
}

impl SvLintCache {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn stats(&self) -> (usize, usize) {
        (self.hits, self.misses)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.hits = 0;
        self.misses = 0;
    }
}

#[derive(Clone, Debug)]
struct CachedSvTreeLint {
    content_hash: u64,
    text_len: usize,
    text: Arc<str>,
    is_testbench: bool,
    waivers: Waivers,
    diagnostics: Vec<CachedFileDiagnostic>,
    fixes: Vec<CachedFileFix>,
}

#[derive(Clone, Debug)]
struct CachedFileDiagnostic {
    severity: Severity,
    code: &'static str,
    message: String,
    range: TextRange,
    labels: Vec<(TextRange, String)>,
    notes: Vec<String>,
}

#[derive(Clone, Debug)]
struct CachedFileFix {
    code: &'static str,
    range: TextRange,
    message: String,
    edits: Vec<(TextRange, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvInterfacePort {
    pub name: String,
    pub interface_name: String,
    pub modport: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvModule {
    pub name: String,
    pub file: FileId,
    pub name_range: TextRange,
    pub params: Vec<SvParam>,
    pub ports: Vec<SvPort>,
    pub interface_ports: Vec<SvInterfacePort>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvParam {
    pub name: String,
    pub local: bool,
    pub is_type: bool,
    pub has_default: bool,
    pub default: Option<SvBits>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvBits {
    pub bits: Vec<bool>,
    pub signed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvPort {
    pub name: String,
    pub direction: SvDirection,
    pub signed: bool,
    pub ty: SvType,
    pub dims: Vec<String>,
    pub packed_ranges: Vec<String>,
    pub unpacked_ranges: Vec<String>,
    pub param_dependent: bool,
    pub dims_depend_on_local: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvDirection {
    Input,
    Output,
    InOut,
    Ref,
    Unspecified,
}

/// Exact SystemVerilog `[left:right]` dimension bounds (ascending or descending).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvRange {
    pub left: i64,
    pub right: i64,
}

impl SvRange {
    pub fn len(&self) -> Option<u32> {
        self.left
            .abs_diff(self.right)
            .checked_add(1)
            .and_then(|length| u32::try_from(length).ok())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SvType {
    /// Scalar (`range: None`) or packed bit-vector (`range: Some([left:right])`).
    Bits {
        width: u32,
        range: Option<SvRange>,
    },
    /// Packed or unpacked array dimension preserving its declared `[left:right]` bounds.
    Array {
        size: u32,
        range: SvRange,
        packed: bool,
        element: Box<SvType>,
    },
    /// Packed struct whose members are listed MSB-first (matching SV and Lucid layout).
    Struct {
        name: Option<String>,
        width: u32,
        members: Vec<(String, SvType)>,
    },
    Unknown,
}

impl SvType {
    pub fn bit_count(&self) -> Option<u32> {
        match self {
            Self::Bits { width, .. } | Self::Struct { width, .. } => Some(*width),
            Self::Array { size, element, .. } => size.checked_mul(element.bit_count()?),
            Self::Unknown => None,
        }
    }

    pub fn has_unpacked(&self) -> bool {
        match self {
            Self::Array {
                packed, element, ..
            } => !*packed || element.has_unpacked(),
            Self::Bits { .. } | Self::Struct { .. } | Self::Unknown => false,
        }
    }
}

pub fn analyze(sources: &[SvSource], headers: &[SvSource], options: &SvOptions) -> SvAnalysis {
    analyze_with_cache(sources, headers, options, None)
}

pub fn analyze_with_cache(
    sources: &[SvSource],
    headers: &[SvSource],
    options: &SvOptions,
    cache: Option<&mut SvLintCache>,
) -> SvAnalysis {
    let fallback = sources.first().or_else(|| headers.first());
    match catch_unwind(AssertUnwindSafe(|| {
        analyze_inner(sources, headers, options, cache)
    })) {
        Ok(analysis) => analysis,
        Err(_) => {
            let Some(source) = fallback else {
                return SvAnalysis::default();
            };
            SvAnalysis {
                diagnostics: vec![internal_error(
                    source.file,
                    &source.path.display().to_string(),
                )],
                diagnostic_fixes: Vec::new(),
                modules: Vec::new(),
                occurrences: Vec::new(),
                probe_sites: Vec::new(),
            }
        }
    }
}

pub fn debug_tree(path: &str, text: &str) -> String {
    let tree = astli::parse::SyntaxTree::parse(path, text.to_owned());
    format!("{:#?}", tree.root())
}

pub fn debug_tokens(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for token in astli::syntax::tokenize(text) {
        if token.kind == SyntaxKind::EOF {
            continue;
        }
        let _ = writeln!(out, "{:?} {:?}", token.kind, token.text(text));
    }
    out
}

/// Returns `true` when `text` contains a `$finish(0)` call (including sized/unbased zero literals
/// such as `$finish('0)` or `$finish(32'd0)`), ignoring comments and string literals.
pub fn has_silent_finish(text: &str) -> bool {
    let tokens: Vec<_> = astli::syntax::tokenize(text)
        .into_iter()
        .filter(|token| !token.kind.is_trivia() && token.kind != SyntaxKind::EOF)
        .collect();

    let mut i = 0;
    while i < tokens.len() {
        if tokens[i].kind == SyntaxKind::SYSTEM_IDENT
            && tokens[i].text(text) == "$finish"
            && tokens
                .get(i + 1)
                .is_some_and(|t| t.kind == SyntaxKind::L_PAREN)
        {
            let mut j = i + 2;
            let mut arg = String::new();
            let mut depth = 1usize;
            while j < tokens.len() && depth > 0 {
                match tokens[j].kind {
                    SyntaxKind::L_PAREN => depth += 1,
                    SyntaxKind::R_PAREN => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                arg.push_str(tokens[j].text(text));
                j += 1;
            }
            if depth == 0 && is_sv_zero_literal(&arg) {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn is_sv_zero_literal(raw: &str) -> bool {
    let clean: String = raw
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '_')
        .collect();
    let mut inner = clean.as_str();
    while let Some(unwrapped) = strip_balanced_outer_parens(inner) {
        inner = unwrapped;
    }
    if inner.is_empty() {
        return false;
    }
    if inner == "'0" {
        return true;
    }
    if let Some((_, digits)) = inner.split_once('\'') {
        let digits = digits.strip_prefix(['s', 'S']).unwrap_or(digits);
        let digits = digits
            .strip_prefix(['b', 'B', 'o', 'O', 'd', 'D', 'h', 'H'])
            .unwrap_or(digits);
        return !digits.is_empty() && digits.chars().all(|ch| ch == '0');
    }
    inner.chars().all(|ch| ch == '0')
}

fn strip_balanced_outer_parens(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'(' || bytes[bytes.len() - 1] != b')' {
        return None;
    }
    let mut depth = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 && idx + 1 < bytes.len() {
                    return None;
                }
            }
            _ => {}
        }
    }
    (depth == 0).then(|| &s[1..s.len() - 1])
}

fn internal_error(file: FileId, path: &str) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        code: "SV0000",
        message: format!("SystemVerilog analysis failed internally for {path}"),
        file,
        range: TextRange::empty(0.into()),
        labels: Vec::new(),
        notes: Vec::new(),
        origin: Origin::SystemVerilog,
    }
}

fn hash_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn analyze_inner(
    sources: &[SvSource],
    headers: &[SvSource],
    options: &SvOptions,
    mut lint_cache: Option<&mut SvLintCache>,
) -> SvAnalysis {
    let reader = OverlayReader::new(sources.iter().chain(headers));
    let source_by_path: HashMap<_, _> = sources
        .iter()
        .chain(headers)
        .map(|source| (clean(&source.path), source.file))
        .collect();
    let text_by_path: HashMap<_, _> = sources
        .iter()
        .chain(headers)
        .map(|source| (clean(&source.path), source.text.as_str()))
        .collect();
    let paths_by_id: HashMap<_, _> = sources
        .iter()
        .chain(headers)
        .map(|source| (source.file, source.path.clone()))
        .collect();
    let mut build = Build::new().include_files(
        sources
            .iter()
            .chain(headers)
            .map(|source| source.path.clone())
            .collect::<Vec<_>>(),
    );
    let mut include_dirs = Vec::new();
    for dir in &options.include_dirs {
        let dir = clean(dir);
        if !dir.as_os_str().is_empty() && !include_dirs.contains(&dir) {
            include_dirs.push(dir);
        }
    }
    for source in sources.iter().chain(headers) {
        if let Some(parent) = source.path.parent() {
            let parent = clean(parent);
            if !include_dirs.contains(&parent) {
                include_dirs.push(parent);
            }
        }
    }
    for include_dir in include_dirs {
        build = build.include_dir(include_dir);
    }
    for (name, value) in &options.defines {
        build = build.define(name.clone(), value.clone());
    }

    let mut session = Session::reading(&reader).building(build);
    let source_files: Vec<_> = sources
        .iter()
        .map(|source| {
            (
                source.file,
                session.add(source.path.clone(), source.text.clone()),
            )
        })
        .collect();

    let mut diagnostics = Vec::new();
    let mut diagnostic_fixes = Vec::new();
    let mut hirs = Vec::with_capacity(source_files.len());
    for (source, (_, file)) in sources.iter().zip(&source_files) {
        let skip_diagnostics = options.skip_diagnostics_files.contains(&source.file);
        let expanded = session.expand(*file);
        if !skip_diagnostics {
            for diagnostic in expanded.diagnostics {
                if !is_known_module_diagnostic(&diagnostic, session.origins(), options) {
                    push_converted_diagnostic(
                        diagnostic,
                        session.origins(),
                        &source_by_path,
                        source.file,
                        &options.skip_diagnostics_files,
                        &mut diagnostics,
                        &mut diagnostic_fixes,
                    );
                }
            }
        }

        let parsed = parse_expanded(&session, &expanded.tokens);
        if !skip_diagnostics {
            for diagnostic in parsed.diagnostics.iter().cloned() {
                if !is_known_module_diagnostic(&diagnostic, session.origins(), options) {
                    push_converted_diagnostic(
                        diagnostic,
                        session.origins(),
                        &source_by_path,
                        source.file,
                        &options.skip_diagnostics_files,
                        &mut diagnostics,
                        &mut diagnostic_fixes,
                    );
                }
            }
        }
        hirs.push(Arc::new(astli::sema::lower(&parsed)));
    }
    let design = Arc::new(Design::new(hirs));
    let elaboration = Elaboration::new(Arc::clone(&design));
    let adapter_file_ids: Vec<_> = source_files.iter().map(|(file, _)| *file).collect();

    let tops = select_built_tops(
        &design,
        &elaboration,
        &adapter_file_ids,
        &options.skip_diagnostics_files,
        &options.top_modules,
    );
    let built = (!tops.is_empty()).then(|| Built::new(&elaboration, &tops));

    if let Some(built) = built.as_ref() {
        for (ast_file, diagnostic) in astli::sema::check_built(&elaboration, built) {
            let fallback = sources
                .get(ast_file.index())
                .map_or(FileId(0), |source| source.file);
            if options.skip_diagnostics_files.contains(&fallback) {
                continue;
            }
            if !is_known_module_diagnostic(&diagnostic, session.origins(), options) {
                push_converted_diagnostic(
                    diagnostic,
                    session.origins(),
                    &source_by_path,
                    fallback,
                    &options.skip_diagnostics_files,
                    &mut diagnostics,
                    &mut diagnostic_fixes,
                );
            }
        }
    }

    for (index, (file, _)) in design.files().enumerate() {
        let fallback = sources.get(index).map_or(FileId(0), |source| source.file);
        if options.skip_diagnostics_files.contains(&fallback) {
            continue;
        }
        for diagnostic in astli::sema::check(&elaboration, file, built.as_ref()) {
            if !is_known_module_diagnostic(&diagnostic, session.origins(), options) {
                push_converted_diagnostic(
                    diagnostic,
                    session.origins(),
                    &source_by_path,
                    fallback,
                    &options.skip_diagnostics_files,
                    &mut diagnostics,
                    &mut diagnostic_fixes,
                );
            }
        }
    }

    let modules = extract_modules(
        &design,
        &elaboration,
        session.origins(),
        &adapter_file_ids,
        &source_by_path,
    );
    let occurrences = extract_occurrences(
        &design,
        &elaboration,
        session.origins(),
        &adapter_file_ids,
        &options.skip_diagnostics_files,
        &source_by_path,
        &text_by_path,
    );
    let probe_sites = probe::extract_probe_sites(
        &design,
        session.origins(),
        &adapter_file_ids,
        &options.skip_diagnostics_files,
        &source_by_path,
        &text_by_path,
    );

    if options.lint {
        let mut config = Config::default();
        let _ = config.set("lowrisc", Level::Allow);
        let mut testbench_config = config.clone();
        let _ = testbench_config.set("variable-initializer", Level::Allow);

        let mut waivers_by_index: Vec<Option<Waivers>> = vec![None; sources.len()];
        let mut live_paths = HashSet::new();

        for (index, source) in sources.iter().enumerate() {
            if options.skip_diagnostics_files.contains(&source.file) {
                continue;
            }
            live_paths.insert(source.path.clone());
            let is_testbench = options.testbench_files.contains(&source.file);
            let active_config = if is_testbench {
                &testbench_config
            } else {
                &config
            };
            let content_hash = hash_text(&source.text);
            let text_len = source.text.len();

            let cached_hit = lint_cache.as_deref().and_then(|cache| {
                let entry = cache.entries.get(&source.path)?;
                (entry.content_hash == content_hash
                    && entry.text_len == text_len
                    && entry.is_testbench == is_testbench
                    && entry.text.as_ref() == source.text.as_str())
                .then(|| entry.clone())
            });

            if let Some(entry) = cached_hit {
                if let Some(cache) = lint_cache.as_deref_mut() {
                    cache.hits += 1;
                }
                emit_cached_tree_lint(&entry, source.file, &mut diagnostics, &mut diagnostic_fixes);
                waivers_by_index[index] = Some(entry.waivers);
            } else {
                if let Some(cache) = lint_cache.as_deref_mut() {
                    cache.misses += 1;
                }
                let tree = SyntaxTree::parse(source.path.clone(), source.text.clone());
                let origins = tree.origins();
                let (waivers, invalid_waivers) = Waivers::read(&tree);
                let mut cached_diags = Vec::new();
                let mut cached_fixes = Vec::new();

                for diagnostic in invalid_waivers {
                    collect_tree_diagnostic(
                        diagnostic,
                        origins,
                        &source_by_path,
                        source.file,
                        &mut cached_diags,
                        &mut cached_fixes,
                    );
                }
                for diagnostic in lint(&tree, &waivers, active_config) {
                    collect_tree_diagnostic(
                        diagnostic,
                        origins,
                        &source_by_path,
                        source.file,
                        &mut cached_diags,
                        &mut cached_fixes,
                    );
                }
                let entry = CachedSvTreeLint {
                    content_hash,
                    text_len,
                    text: Arc::from(source.text.as_str()),
                    is_testbench,
                    waivers: waivers.clone(),
                    diagnostics: cached_diags,
                    fixes: cached_fixes,
                };
                emit_cached_tree_lint(&entry, source.file, &mut diagnostics, &mut diagnostic_fixes);
                if let Some(cache) = lint_cache.as_deref_mut() {
                    cache.entries.insert(source.path.clone(), entry);
                }
                waivers_by_index[index] = Some(waivers);
            }
        }

        if let Some(cache) = lint_cache {
            cache.entries.retain(|path, _| live_paths.contains(path));
        }

        let linter = Linter::new(&elaboration, built.as_ref(), [&config, &testbench_config]);
        for (index, (design_file, _)) in design.files().enumerate() {
            let Some(source) = sources.get(index) else {
                continue;
            };
            if options.skip_diagnostics_files.contains(&source.file) {
                continue;
            }
            let Some(waivers) = waivers_by_index[index].as_ref() else {
                continue;
            };
            let active_config = if options.testbench_files.contains(&source.file) {
                &testbench_config
            } else {
                &config
            };
            for diagnostic in linter.lint(design_file, session.origins(), waivers, active_config) {
                if !is_known_module_diagnostic(&diagnostic, session.origins(), options) {
                    push_converted_diagnostic(
                        diagnostic,
                        session.origins(),
                        &source_by_path,
                        source.file,
                        &options.skip_diagnostics_files,
                        &mut diagnostics,
                        &mut diagnostic_fixes,
                    );
                }
            }
        }
    }

    sort_and_dedup(&mut diagnostics, |file| {
        paths_by_id.get(&file).cloned().unwrap_or_default()
    });
    diagnostic_fixes.sort_by(|left, right| {
        paths_by_id
            .get(&left.file)
            .cmp(&paths_by_id.get(&right.file))
            .then_with(|| left.range.start().cmp(&right.range.start()))
            .then_with(|| left.range.end().cmp(&right.range.end()))
            .then_with(|| left.code.cmp(right.code))
            .then_with(|| left.message.cmp(&right.message))
            .then_with(|| {
                let left_edits = left.edits.iter().map(|e| {
                    (
                        paths_by_id.get(&e.file),
                        e.range.start(),
                        e.range.end(),
                        e.replacement.as_str(),
                    )
                });
                let right_edits = right.edits.iter().map(|e| {
                    (
                        paths_by_id.get(&e.file),
                        e.range.start(),
                        e.range.end(),
                        e.replacement.as_str(),
                    )
                });
                left_edits.cmp(right_edits)
            })
    });
    diagnostic_fixes.dedup();
    SvAnalysis {
        diagnostics,
        diagnostic_fixes,
        modules,
        occurrences,
        probe_sites,
    }
}

fn select_built_tops(
    design: &Design,
    elaboration: &Elaboration,
    adapter_file_ids: &[FileId],
    skip_files: &HashSet<FileId>,
    explicit_tops: &[String],
) -> Vec<BodyId> {
    let explicit: HashSet<&str> = explicit_tops.iter().map(String::as_str).collect();
    let mut instantiated_in_sv = HashSet::<String>::new();
    for (index, (_, hir)) in design.files().enumerate() {
        if adapter_file_ids
            .get(index)
            .is_some_and(|file| skip_files.contains(file))
        {
            continue;
        }
        for (_, sym) in hir.symbols() {
            if let SymbolKind::Instance(inst) = &sym.kind {
                instantiated_in_sv.insert(inst.definition.text.to_string());
            }
        }
    }

    let mut tops = Vec::new();
    let mut seen_bodies = HashSet::new();
    for (index, (file, hir)) in design.files().enumerate() {
        if adapter_file_ids
            .get(index)
            .is_some_and(|file_id| skip_files.contains(file_id))
        {
            continue;
        }
        for (_, scope) in hir.scopes() {
            if scope.kind != ScopeKind::Definition
                || !scope
                    .parent
                    .is_some_and(|parent| hir[parent].kind == ScopeKind::File)
            {
                continue;
            }
            let Some(owner) = scope.owner else {
                continue;
            };
            let symbol_ref = SymbolRef {
                file,
                symbol: owner,
            };
            let symbol = design.symbol(symbol_ref);
            let SymbolKind::Definition {
                keyword,
                overridable,
                prototype: false,
                ..
            } = &symbol.kind
            else {
                continue;
            };
            if *keyword != SyntaxKind::MODULE_KW {
                continue;
            }
            let name = symbol.name.text.as_ref();
            let is_explicit = explicit.contains(name);
            let has_required_param = overridable.iter().any(|&param_id| {
                matches!(
                    &hir[param_id].kind,
                    SymbolKind::Parameter(param) if param.value.is_none()
                )
            });
            let should_seed =
                is_explicit || (!instantiated_in_sv.contains(name) && !has_required_param);
            if should_seed
                && let Some(body) = elaboration.body(symbol_ref)
                && seen_bodies.insert(body)
            {
                tops.push(body);
            }
        }
    }
    tops
}

fn collect_tree_diagnostic(
    diagnostic: AstDiagnostic,
    origins: &Origins,
    source_by_path: &HashMap<PathBuf, FileId>,
    fallback: FileId,
    cached_diags: &mut Vec<CachedFileDiagnostic>,
    cached_fixes: &mut Vec<CachedFileFix>,
) {
    let converted = convert_diagnostic(&diagnostic, origins, source_by_path, fallback);
    if let Some(fix) = extract_diagnostic_fix(&diagnostic, &converted, origins, source_by_path)
        && fix.edits.iter().all(|edit| edit.file == fallback)
    {
        cached_fixes.push(CachedFileFix {
            code: fix.code,
            range: fix.range,
            message: fix.message,
            edits: fix
                .edits
                .into_iter()
                .map(|edit| (edit.range, edit.replacement))
                .collect(),
        });
    }
    cached_diags.push(CachedFileDiagnostic {
        severity: converted.severity,
        code: converted.code,
        message: converted.message,
        range: converted.range,
        labels: converted
            .labels
            .into_iter()
            .map(|label| (label.range, label.message))
            .collect(),
        notes: converted.notes,
    });
}

fn emit_cached_tree_lint(
    entry: &CachedSvTreeLint,
    file: FileId,
    diagnostics: &mut Vec<Diagnostic>,
    diagnostic_fixes: &mut Vec<SvDiagnosticFix>,
) {
    for diag in &entry.diagnostics {
        diagnostics.push(Diagnostic {
            severity: diag.severity,
            code: diag.code,
            message: diag.message.clone(),
            file,
            range: diag.range,
            labels: diag
                .labels
                .iter()
                .map(|(range, message)| Label {
                    file,
                    range: *range,
                    message: message.clone(),
                })
                .collect(),
            notes: diag.notes.clone(),
            origin: Origin::SystemVerilog,
        });
    }
    for fix in &entry.fixes {
        diagnostic_fixes.push(SvDiagnosticFix {
            code: fix.code,
            file,
            range: fix.range,
            message: fix.message.clone(),
            edits: fix
                .edits
                .iter()
                .map(|(range, replacement)| SvTextEdit {
                    file,
                    range: *range,
                    replacement: replacement.clone(),
                })
                .collect(),
        });
    }
}

/// Layout options for SystemVerilog formatting via `astli-fmt`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvFormatOptions {
    /// Spaces per indentation level (default: 2).
    pub indent: usize,
    /// Maximum line width in columns (default: 100).
    pub width: usize,
    /// Maximum alignment padding in columns (default: 12).
    pub max_pad: usize,
}

impl Default for SvFormatOptions {
    fn default() -> Self {
        let defaults = astli::fmt::Options::default();
        Self {
            indent: defaults.indent,
            width: defaults.width,
            max_pad: defaults.max_pad,
        }
    }
}

pub fn format(path: &Path, text: &str) -> Result<String, String> {
    format_with_options(path, text, SvFormatOptions::default())
}

pub fn format_with_options(
    path: &Path,
    text: &str,
    options: SvFormatOptions,
) -> Result<String, String> {
    let tree = SyntaxTree::parse(path.to_owned(), text.to_owned());
    let fmt_options = astli::fmt::Options {
        width: options.width,
        indent: options.indent,
        max_pad: options.max_pad,
    };
    format_result(astli::fmt::format(&tree, &fmt_options))
}

fn format_result(result: Result<String, astli::fmt::Refusal>) -> Result<String, String> {
    result.map_err(|refusal| refusal.to_string())
}

fn extract_occurrences(
    design: &Design,
    elaboration: &Elaboration,
    origins: &Origins,
    adapter_file_ids: &[FileId],
    skip_files: &HashSet<FileId>,
    source_by_path: &HashMap<PathBuf, FileId>,
    text_by_path: &HashMap<PathBuf, &str>,
) -> Vec<SvOccurrence> {
    let mut occurrences = Vec::new();
    for (index, (design_file, hir)) in design.files().enumerate() {
        if adapter_file_ids
            .get(index)
            .is_some_and(|file| skip_files.contains(file))
        {
            continue;
        }
        'sites: for site in Sites::new(design, design_file, origins).iter() {
            let spelled = origins.spelled(site.span);
            let text = origins.slice(spelled);
            let Some((file, range)) =
                occurrence_location(spelled, text, origins, source_by_path, text_by_path)
            else {
                continue;
            };
            if skip_files.contains(&file) {
                continue;
            }
            let Some((key, decl)) = (match site.kind {
                SiteKind::Declaration(symbol) => {
                    symbol_key(design, symbol, origins, source_by_path, text_by_path)
                        .map(|key| (key, true))
                }
                SiteKind::Use(_, Resolution::Declared(symbol)) => {
                    symbol_key(design, symbol, origins, source_by_path, text_by_path)
                        .map(|key| (key, false))
                }
                SiteKind::Definition {
                    instance,
                    definition,
                } => {
                    let key = match definition {
                        Some(symbol) => {
                            match symbol_key(design, symbol, origins, source_by_path, text_by_path)
                            {
                                Some(
                                    key @ (SvSymbolKey::Module(_) | SvSymbolKey::Interface(_)),
                                ) => key,
                                _ => continue 'sites,
                            }
                        }
                        None => {
                            let SymbolKind::Instance(instance) = &hir[instance].kind else {
                                continue 'sites;
                            };
                            SvSymbolKey::Module(instance.definition.text.to_string())
                        }
                    };
                    Some((key, false))
                }
                SiteKind::Formal { instance, formal } => {
                    let key = match formal {
                        Some(symbol) => {
                            symbol_key(design, symbol, origins, source_by_path, text_by_path)
                        }
                        None => {
                            let SymbolKind::Instance(instance_symbol) = &hir[instance].kind else {
                                continue 'sites;
                            };
                            let Some(is_parameter) =
                                unresolved_formal_side(hir, instance, spelled, origins)
                            else {
                                continue 'sites;
                            };
                            let module = instance_symbol.definition.text.to_string();
                            if is_parameter {
                                Some(SvSymbolKey::Param(module, text.to_owned()))
                            } else {
                                Some(SvSymbolKey::Port(module, text.to_owned()))
                            }
                        }
                    };
                    key.map(|key| (key, false))
                }
                SiteKind::Package(Some(symbol)) => {
                    symbol_key(design, symbol, origins, source_by_path, text_by_path)
                        .map(|key| (key, false))
                }
                SiteKind::Imported(Resolution::Declared(symbol)) => {
                    symbol_key(design, symbol, origins, source_by_path, text_by_path)
                        .map(|key| (key, false))
                }
                SiteKind::Target(_, Some(symbol)) => {
                    symbol_key(design, symbol, origins, source_by_path, text_by_path)
                        .map(|key| (key, false))
                }
                SiteKind::Field => Some((SvSymbolKey::Field(file, range), true)),
                SiteKind::Member { expr, scope } => {
                    let body = elaboration.body_at(design_file, scope);
                    elaboration.member(body, expr).and_then(|member| {
                        let decl_spelled = origins.spelled(member.span);
                        let (decl_file, decl_range) = occurrence_location(
                            decl_spelled,
                            &member.name,
                            origins,
                            source_by_path,
                            text_by_path,
                        )?;
                        Some((SvSymbolKey::Field(decl_file, decl_range), false))
                    })
                }
                SiteKind::Use(_, _)
                | SiteKind::Positional { .. }
                | SiteKind::Package(None)
                | SiteKind::Imported(_)
                | SiteKind::Target(_, None) => None,
            }) else {
                continue;
            };
            occurrences.push(SvOccurrence {
                file,
                range,
                key,
                decl,
            });
        }
    }

    extract_preprocessor_occurrences(origins, skip_files, source_by_path, &mut occurrences);

    occurrences.sort_by_key(|occurrence| {
        (
            occurrence.file,
            occurrence.range.start(),
            occurrence.range.end(),
            occurrence.decl,
        )
    });
    occurrences.dedup();
    occurrences
}

fn extract_preprocessor_occurrences(
    origins: &Origins,
    skip_files: &HashSet<FileId>,
    source_by_path: &HashMap<PathBuf, FileId>,
    occurrences: &mut Vec<SvOccurrence>,
) {
    // Index `` `include "..." `` directives pointing at workspace header files.
    for src_id in origins.files() {
        let Some(site) = origins.included_from(src_id) else {
            continue;
        };
        let Some(target_path) = origins.path(src_id) else {
            continue;
        };
        let Some(&target_file) = source_by_path.get(&clean(target_path)) else {
            continue;
        };
        if skip_files.contains(&target_file) {
            continue;
        }
        let site_spelled = origins.spelled(site);
        let Some(includer_path) = origins.path(site_spelled.src_id) else {
            continue;
        };
        let Some(&includer_file) = source_by_path.get(&clean(includer_path)) else {
            continue;
        };
        if skip_files.contains(&includer_file) {
            continue;
        }
        let site_text = origins.slice(site_spelled);
        let range = include_path_range(site_spelled.start, site_text);
        occurrences.push(SvOccurrence {
            file: includer_file,
            range,
            key: SvSymbolKey::Include(target_file),
            decl: false,
        });
    }

    // Index macro expansions and their `` `define `` declarations.
    for (_, expansion) in origins.expansions() {
        let Some(def_span) = expansion.def else {
            continue;
        };
        let def_spelled = origins.spelled(def_span);
        let Some(def_path) = origins.path(def_spelled.src_id) else {
            continue;
        };
        let Some(&def_file) = source_by_path.get(&clean(def_path)) else {
            continue;
        };
        if skip_files.contains(&def_file) {
            continue;
        }
        let def_text = origins.slice(def_spelled);
        let Some((def_name, def_range)) = macro_define_name_range(def_spelled.start, def_text)
        else {
            continue;
        };
        let key = SvSymbolKey::Macro(def_file, def_range);
        occurrences.push(SvOccurrence {
            file: def_file,
            range: def_range,
            key: key.clone(),
            decl: true,
        });

        let call_spelled = origins.spelled(expansion.name);
        let Some(call_path) = origins.path(call_spelled.src_id) else {
            continue;
        };
        let Some(&call_file) = source_by_path.get(&clean(call_path)) else {
            continue;
        };
        if skip_files.contains(&call_file) {
            continue;
        }
        let call_text = origins.slice(call_spelled);
        if let Some(stripped) = call_text.strip_prefix('`')
            && stripped == def_name
        {
            let call_range = TextRange::new(
                TextSize::from(call_spelled.start + 1),
                TextSize::from(call_spelled.end),
            );
            occurrences.push(SvOccurrence {
                file: call_file,
                range: call_range,
                key,
                decl: false,
            });
        }
    }
}

fn include_path_range(base_start: u32, site_text: &str) -> TextRange {
    for (open, close) in [('"', '"'), ('<', '>')] {
        if let Some(start) = site_text.find(open)
            && let Some(end_rel) = site_text[start + 1..].find(close)
        {
            let end = start + 1 + end_rel + 1;
            return TextRange::new(
                TextSize::from(base_start + start as u32),
                TextSize::from(base_start + end as u32),
            );
        }
    }
    let trimmed = site_text.trim_end();
    TextRange::new(
        TextSize::from(base_start),
        TextSize::from(base_start + trimmed.len() as u32),
    )
}

fn macro_define_name_range(base_start: u32, def_text: &str) -> Option<(&str, TextRange)> {
    let mut offset = 0usize;
    let mut saw_define = false;
    for token in astli::syntax::tokenize(def_text) {
        let len = token.len() as usize;
        let tok_start = offset;
        let tok_end = offset + len;
        offset = tok_end;
        if token.kind.is_trivia() || token.kind == SyntaxKind::EOF {
            continue;
        }
        let slice = def_text.get(tok_start..tok_end)?;
        if !saw_define {
            if slice == "`define" {
                saw_define = true;
                continue;
            }
            return None;
        }
        return Some((
            slice,
            TextRange::new(
                TextSize::from(base_start + tok_start as u32),
                TextSize::from(base_start + tok_end as u32),
            ),
        ));
    }
    None
}

fn sv_local_kind(kind: &SymbolKind) -> SvLocalKind {
    match kind {
        SymbolKind::Net(_) => SvLocalKind::Net,
        SymbolKind::Variable(_) | SymbolKind::Port(_) => SvLocalKind::Variable,
        SymbolKind::Parameter(_) => SvLocalKind::Parameter,
        SymbolKind::Typedef(ty) => match ty.kind {
            TypeKind::Struct { .. } => SvLocalKind::Struct,
            TypeKind::Enum(_) => SvLocalKind::Enum,
            _ => SvLocalKind::Typedef,
        },
        SymbolKind::EnumMember { .. } => SvLocalKind::EnumVariant,
        SymbolKind::Instance(_) => SvLocalKind::Instance,
        SymbolKind::Subroutine { keyword, .. } => {
            if *keyword == SyntaxKind::TASK_KW {
                SvLocalKind::Task
            } else {
                SvLocalKind::Function
            }
        }
        SymbolKind::Genvar(_) => SvLocalKind::Genvar,
        SymbolKind::Modport(_) => SvLocalKind::Modport,
        SymbolKind::Block(_) | SymbolKind::Label(_) => SvLocalKind::Block,
        _ => SvLocalKind::Other,
    }
}

fn symbol_key(
    design: &Design,
    symbol_ref: SymbolRef,
    origins: &Origins,
    source_by_path: &HashMap<PathBuf, FileId>,
    text_by_path: &HashMap<PathBuf, &str>,
) -> Option<SvSymbolKey> {
    let symbol = design.symbol(symbol_ref);
    let name = symbol.name.text.to_string();
    let hir = &design[symbol_ref.file];
    match &symbol.kind {
        SymbolKind::Definition { keyword, .. } => match keyword {
            SyntaxKind::PACKAGE_KW => Some(SvSymbolKey::Package(name)),
            SyntaxKind::INTERFACE_KW => Some(SvSymbolKey::Interface(name)),
            _ => Some(SvSymbolKey::Module(name)),
        },
        SymbolKind::Class(_) => occurrence_location(
            origins.spelled(symbol.name.span),
            &name,
            origins,
            source_by_path,
            text_by_path,
        )
        .map(|(file, range)| SvSymbolKey::Class(file, range)),
        SymbolKind::Port(_) => {
            if hir[symbol.scope].kind == ScopeKind::Definition {
                enclosing_definition_name(design, symbol_ref)
                    .map(|module| SvSymbolKey::Port(module, name))
            } else {
                occurrence_location(
                    origins.spelled(symbol.name.span),
                    &name,
                    origins,
                    source_by_path,
                    text_by_path,
                )
                .map(|(file, range)| SvSymbolKey::Local(file, range, SvLocalKind::Variable))
            }
        }
        SymbolKind::Parameter(param) => {
            let in_non_package_def = hir[symbol.scope].kind == ScopeKind::Definition
                && hir[symbol.scope].owner.is_some_and(|owner| {
                    matches!(
                        hir[owner].kind,
                        SymbolKind::Definition { keyword, .. }
                            if keyword != SyntaxKind::PACKAGE_KW
                    )
                });
            if in_non_package_def && !param.is_local() {
                enclosing_definition_name(design, symbol_ref)
                    .map(|module| SvSymbolKey::Param(module, name))
            } else {
                occurrence_location(
                    origins.spelled(symbol.name.span),
                    &name,
                    origins,
                    source_by_path,
                    text_by_path,
                )
                .map(|(file, range)| SvSymbolKey::Local(file, range, SvLocalKind::Parameter))
            }
        }
        kind => {
            let local_kind = sv_local_kind(kind);
            occurrence_location(
                origins.spelled(symbol.name.span),
                &name,
                origins,
                source_by_path,
                text_by_path,
            )
            .map(|(file, range)| SvSymbolKey::Local(file, range, local_kind))
        }
    }
}

fn enclosing_definition_name(design: &Design, symbol_ref: SymbolRef) -> Option<String> {
    let hir = &design[symbol_ref.file];
    let scope = hir.enclosing(design.symbol(symbol_ref).scope, ScopeKind::Definition)?;
    let owner = hir[scope].owner?;
    Some(
        design
            .symbol(SymbolRef {
                file: symbol_ref.file,
                symbol: owner,
            })
            .name
            .text
            .to_string(),
    )
}

fn unresolved_formal_side(
    hir: &Hir,
    instance: astli::sema::SymbolId,
    span: Span,
    origins: &Origins,
) -> Option<bool> {
    let SymbolKind::Instance(instance) = &hir[instance].kind else {
        return None;
    };
    for (is_parameter, arguments) in [(true, &instance.parameters), (false, &instance.connections)]
    {
        for argument in arguments {
            let name = match argument {
                astli::sema::Arg::Named { name, .. } | astli::sema::Arg::Implicit { name, .. } => {
                    name
                }
                astli::sema::Arg::Positional(_) | astli::sema::Arg::Wildcard(_) => continue,
            };
            if origins.spelled(name.span) == span {
                return Some(is_parameter);
            }
        }
    }
    None
}

fn occurrence_location(
    span: Span,
    expected: &str,
    origins: &Origins,
    source_by_path: &HashMap<PathBuf, FileId>,
    text_by_path: &HashMap<PathBuf, &str>,
) -> Option<(FileId, TextRange)> {
    let path = clean(origins.path(span.src_id)?);
    let file = *source_by_path.get(&path)?;
    let text = text_by_path.get(&path)?;
    let spelling = text.get(span.start as usize..span.end as usize)?;
    if spelling != expected {
        return None;
    }
    Some((
        file,
        TextRange::new(TextSize::from(span.start), TextSize::from(span.end)),
    ))
}

struct SyntacticPortInfo {
    unpacked_sizes: Option<Vec<String>>,
    packed_sizes: Option<Vec<String>>,
    packed_ranges: Vec<String>,
    unpacked_ranges: Vec<String>,
    packed_complete: bool,
    unpacked_complete: bool,
    param_dependent: bool,
    base_type_dependent: bool,
    dims_depend_on_local: bool,
}

fn extract_modules(
    design: &Design,
    elaboration: &Elaboration,
    origins: &Origins,
    source_files: &[FileId],
    source_by_path: &HashMap<PathBuf, FileId>,
) -> Vec<SvModule> {
    let mut bodies = Vec::new();
    let mut param_has_default = HashMap::new();
    let mut port_hir_symbols = HashMap::new();
    let mut syntactic_ports = HashMap::new();
    for (file, hir) in design.files() {
        for (_, scope) in hir.scopes() {
            if scope.kind != ScopeKind::Definition {
                continue;
            }
            let Some(owner) = scope.owner else {
                continue;
            };
            let symbol_ref = SymbolRef {
                file,
                symbol: owner,
            };
            let SymbolKind::Definition {
                scope: def_scope,
                parameters,
                ports,
                ..
            } = &design.symbol(symbol_ref).kind
            else {
                continue;
            };
            if let Some(body) = elaboration.body(symbol_ref) {
                bodies.push(body);
            }

            let definition_name = design.symbol(symbol_ref).name.text.to_string();
            let module_param_names: HashSet<String> = parameters
                .iter()
                .filter(|&&parameter| {
                    !matches!(
                        &hir[parameter].kind,
                        SymbolKind::Parameter(param) if param.is_local()
                    )
                })
                .map(|&parameter| hir[parameter].name.text.to_string())
                .collect();
            let mut dependent_names = module_param_names.clone();
            let mut localparam_names = HashSet::new();

            // Record syntactic default presence for every parameter (both header and body)
            // and collect localparams/typedefs so transitive parameter dependencies
            // (e.g. `localparam W2 = W * 2; typedef logic [W-1:0] word_t;`) propagate
            // into `port.param_dependent` and `port.dims_depend_on_local`.
            let mut local_deps: Vec<(String, Vec<&str>)> = Vec::new();
            let mut seen_decls = HashSet::new();
            let body_decls = hir[*def_scope].members.iter().filter_map(|member| {
                let Member::Declare(sym_id) = member else {
                    return None;
                };
                Some(*sym_id)
            });
            for sym_id in parameters.iter().copied().chain(body_decls) {
                if !seen_decls.insert(sym_id) {
                    continue;
                }
                match &hir[sym_id].kind {
                    SymbolKind::Parameter(param) => {
                        let name = hir[sym_id].name.text.to_string();
                        param_has_default.insert(
                            (file.index(), definition_name.clone(), name.clone()),
                            param.value.is_some(),
                        );
                        if param.is_local() {
                            localparam_names.insert(name.clone());
                            let mut texts = Vec::new();
                            collect_type_texts(hir, &param.ty, origins, &mut texts);
                            if let Some(expr) = param.value {
                                texts.push(origins.slice(hir[expr].span));
                            }
                            local_deps.push((name, texts));
                        }
                    }
                    SymbolKind::Typedef(ty) => {
                        let name = hir[sym_id].name.text.to_string();
                        let mut texts = Vec::new();
                        collect_type_texts(hir, ty, origins, &mut texts);
                        local_deps.push((name, texts));
                    }
                    _ => {}
                }
            }
            loop {
                let mut changed = false;
                for (name, texts) in &local_deps {
                    if dependent_names.contains(name) {
                        continue;
                    }
                    if texts.iter().any(|text| {
                        dependent_names
                            .iter()
                            .any(|dep| contains_identifier(text, dep))
                    }) {
                        dependent_names.insert(name.clone());
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }

            let mut local_or_derived_names = localparam_names;
            for name in &dependent_names {
                if !module_param_names.contains(name) {
                    local_or_derived_names.insert(name.clone());
                }
            }

            for &port_id in ports {
                let SymbolKind::Port(port) = &hir[port_id].kind else {
                    continue;
                };
                let key = (
                    file.index(),
                    definition_name.clone(),
                    hir[port_id].name.text.to_string(),
                );
                port_hir_symbols.insert(
                    key.clone(),
                    SymbolRef {
                        file,
                        symbol: port_id,
                    },
                );
                let (unpacked_sizes, packed_sizes) =
                    sv_port_dimension_parts(hir, &port.ty, origins);
                let (packed_ranges, unpacked_ranges, packed_complete, unpacked_complete) =
                    sv_port_ranges(hir, &port.ty, origins);
                let param_dependent =
                    port_type_is_parameter_dependent(hir, &port.ty, origins, &dependent_names);
                let base_type_dependent =
                    port_base_type_is_parameter_dependent(hir, &port.ty, origins, &dependent_names);
                let dims_depend_on_local = param_dependent
                    && (base_type_dependent
                        || port_dims_use_any_identifier(
                            hir,
                            &port.ty,
                            origins,
                            &local_or_derived_names,
                        )
                        || unpacked_sizes.is_none()
                        || packed_sizes.is_none()
                        || !packed_complete
                        || !unpacked_complete);
                syntactic_ports.insert(
                    key,
                    SyntacticPortInfo {
                        unpacked_sizes,
                        packed_sizes,
                        packed_ranges,
                        unpacked_ranges,
                        packed_complete,
                        unpacked_complete,
                        param_dependent,
                        base_type_dependent,
                        dims_depend_on_local,
                    },
                );
            }
        }
    }

    let hierarchy = Hierarchy::new(elaboration, &bodies);
    hierarchy
        .bodies
        .into_iter()
        .filter_map(|body| {
            let definition = body.definition?;
            if definition.keyword != "module" {
                return None;
            }
            let (ast_file, name_span) = definition.at;
            let source_file = *source_files.get(ast_file.index())?;
            let (name_file, name_range) =
                source_location(name_span, origins, source_by_path, source_file);
            let name_range = if name_file == source_file {
                name_range
            } else {
                TextRange::empty(TextSize::from(0))
            };
            let params =
                definition
                    .parameters
                    .into_iter()
                    .map(|parameter| {
                        let is_type = matches!(parameter.value, ParameterValue::Type(_));
                        let pkey = (
                            ast_file.index(),
                            definition.name.to_string(),
                            parameter.name.to_string(),
                        );
                        let default = match &parameter.value {
                            ParameterValue::Value { value, .. } => sv_bits(value),
                            ParameterValue::Type(_) => None,
                        };
                        let has_default = param_has_default.get(&pkey).copied().unwrap_or(
                            match &parameter.value {
                                ParameterValue::Value { value, .. } => {
                                    parameter.default && !matches!(value, Value::Unknown)
                                }
                                ParameterValue::Type(ty) => !matches!(ty, Ty::Unknown),
                            },
                        );
                        SvParam {
                            name: parameter.name.into(),
                            local: parameter.local,
                            is_type,
                            has_default,
                            default,
                        }
                    })
                    .collect();
            let mut ports = Vec::new();
            let mut interface_ports = Vec::new();
            for port in definition.ports {
                match port {
                    PortEntry::Interface {
                        name,
                        ty: (_, span),
                    } => {
                        let key = (
                            ast_file.index(),
                            definition.name.to_string(),
                            name.to_string(),
                        );
                        let (interface_name, modport) = port_hir_symbols
                            .get(&key)
                            .and_then(|&sym| {
                                let hir = &design[sym.file];
                                let SymbolKind::Port(hir_port) = &hir[sym.symbol].kind else {
                                    return None;
                                };
                                extract_interface_port_type(hir, &hir_port.ty, origins)
                            })
                            .unwrap_or_else(|| parse_interface_port_type(origins.slice(span)));
                        interface_ports.push(SvInterfacePort {
                            name: name.into(),
                            interface_name,
                            modport,
                        });
                    }
                    PortEntry::Data {
                        name,
                        direction,
                        ty,
                    } => {
                        let key = (
                            ast_file.index(),
                            definition.name.to_string(),
                            name.to_string(),
                        );
                        let info = syntactic_ports.get(&key);
                        let param_dependent = info.is_some_and(|info| info.param_dependent);
                        let base_type_dependent = info.is_some_and(|info| info.base_type_dependent);
                        let dims_depend_on_local =
                            info.is_some_and(|info| info.dims_depend_on_local);
                        let (elab_packed, elab_unpacked) = elaborated_ty_ranges(&ty);
                        let (elab_packed_sizes, elab_unpacked_sizes) = elaborated_ty_dim_sizes(&ty);
                        let (packed_ranges, unpacked_ranges) = if !param_dependent
                            && (!elab_packed.is_empty() || !elab_unpacked.is_empty())
                        {
                            (elab_packed, elab_unpacked)
                        } else {
                            let (mut packed, mut unpacked, packed_complete, unpacked_complete) =
                                info.map_or((Vec::new(), Vec::new(), true, true), |info| {
                                    (
                                        info.packed_ranges.clone(),
                                        info.unpacked_ranges.clone(),
                                        info.packed_complete,
                                        info.unpacked_complete,
                                    )
                                });
                            if packed_complete && packed.len() < elab_packed.len() {
                                packed.extend_from_slice(&elab_packed[packed.len()..]);
                            }
                            if unpacked_complete && unpacked.len() < elab_unpacked.len() {
                                unpacked.extend_from_slice(&elab_unpacked[unpacked.len()..]);
                            }
                            (packed, unpacked)
                        };
                        let dims = match info.and_then(|info| {
                            Some((info.unpacked_sizes.clone()?, info.packed_sizes.clone()?))
                        }) {
                            Some((mut unpacked_sizes, mut packed_sizes)) => {
                                if !base_type_dependent {
                                    if unpacked_sizes.len() < elab_unpacked_sizes.len() {
                                        unpacked_sizes.extend_from_slice(
                                            &elab_unpacked_sizes[unpacked_sizes.len()..],
                                        );
                                    }
                                    if packed_sizes.len() < elab_packed_sizes.len() {
                                        packed_sizes.extend_from_slice(
                                            &elab_packed_sizes[packed_sizes.len()..],
                                        );
                                    }
                                }
                                unpacked_sizes.extend(packed_sizes);
                                unpacked_sizes
                            }
                            None => Vec::new(),
                        };
                        ports.push(SvPort {
                            param_dependent,
                            dims_depend_on_local,
                            name: name.into(),
                            direction: sv_direction(direction),
                            signed: ty_is_signed(&ty),
                            ty: sv_type(&ty),
                            dims,
                            packed_ranges,
                            unpacked_ranges,
                        });
                    }
                }
            }
            Some(SvModule {
                name: definition.name.into(),
                file: source_file,
                name_range,
                params,
                ports,
                interface_ports,
            })
        })
        .collect()
}

pub(crate) fn sv_direction(direction: Option<&str>) -> SvDirection {
    match direction {
        Some("input") => SvDirection::Input,
        Some("output") => SvDirection::Output,
        Some("inout") => SvDirection::InOut,
        Some("ref") => SvDirection::Ref,
        _ => SvDirection::Unspecified,
    }
}

pub(crate) fn extract_interface_port_type(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
) -> Option<(String, Option<String>)> {
    let TypeKind::Named(named) = ty.kind else {
        return None;
    };
    match &hir[named].kind {
        astli::sema::ExprKind::Member { base, name } => Some((
            origins.slice(hir[*base].span).trim().to_owned(),
            Some(name.text.to_string()),
        )),
        _ => Some(parse_interface_port_type(origins.slice(hir[named].span))),
    }
}

pub(crate) fn parse_interface_port_type(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if let Some((iface, modport)) = trimmed.split_once('.') {
        let iface = iface.trim();
        let modport = modport.trim();
        (
            iface.to_owned(),
            (!modport.is_empty()).then(|| modport.to_owned()),
        )
    } else {
        (trimmed.to_owned(), None)
    }
}

fn sv_dim_size_expr(hir: &Hir, dimension: &Dim, origins: &Origins) -> Option<String> {
    match dimension {
        Dim::Range(msb, lsb) => {
            let msb = origins.slice(hir[*msb].span);
            let lsb = origins.slice(hir[*lsb].span);
            Some(format!(
                "(({msb}) >= ({lsb}) ? ({msb}) - ({lsb}) + 1 : ({lsb}) - ({msb}) + 1)"
            ))
        }
        Dim::Single(size) => {
            let text = origins.slice(hir[*size].span).trim();
            (!text.is_empty() && text != "$").then(|| format!("({text})"))
        }
        Dim::Empty | Dim::Wildcard => None,
    }
}

fn sv_port_dimension_parts(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
) -> (Option<Vec<String>>, Option<Vec<String>>) {
    let packed = ty.packed.min(ty.dims.len());
    let unpacked_sizes = ty.dims[packed..]
        .iter()
        .map(|dimension| sv_dim_size_expr(hir, dimension, origins))
        .collect();
    let packed_sizes = ty.dims[..packed]
        .iter()
        .map(|dimension| sv_dim_size_expr(hir, dimension, origins))
        .collect();
    (unpacked_sizes, packed_sizes)
}

fn sv_port_ranges(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
) -> (Vec<String>, Vec<String>, bool, bool) {
    let format_dim = |dimension: &Dim| -> Option<String> {
        match dimension {
            Dim::Range(msb, lsb) => {
                let msb = origins.slice(origins.reported_at(hir[*msb].span)).trim();
                let lsb = origins.slice(origins.reported_at(hir[*lsb].span)).trim();
                (!msb.is_empty() && !lsb.is_empty()).then(|| format!("[{msb}:{lsb}]"))
            }
            Dim::Single(size) => {
                let text = origins.slice(origins.reported_at(hir[*size].span)).trim();
                (!text.is_empty() && text != "$").then(|| format!("[{text}]"))
            }
            Dim::Empty | Dim::Wildcard => None,
        }
    };
    let packed = ty.packed.min(ty.dims.len());
    let packed_slice = &ty.dims[..packed];
    let unpacked_slice = &ty.dims[packed..];
    let packed_ranges: Vec<String> = packed_slice.iter().filter_map(format_dim).collect();
    let unpacked_ranges: Vec<String> = unpacked_slice.iter().filter_map(format_dim).collect();
    let packed_complete = packed_ranges.len() == packed_slice.len();
    let unpacked_complete = unpacked_ranges.len() == unpacked_slice.len();
    (
        packed_ranges,
        unpacked_ranges,
        packed_complete,
        unpacked_complete,
    )
}

pub(crate) fn elaborated_ty_ranges(ty: &Ty) -> (Vec<String>, Vec<String>) {
    let mut unpacked = Vec::new();
    let mut current = ty;
    while let Ty::Array(array) = current {
        unpacked.push(format!("[{}:{}]", array.left, array.right));
        current = &array.element;
    }
    let mut packed = Vec::new();
    if let Ty::Packed(p) = current {
        collect_packed_ranges(p, &mut packed);
    }
    (packed, unpacked)
}

fn elaborated_ty_dim_sizes(ty: &Ty) -> (Vec<String>, Vec<String>) {
    let mut unpacked = Vec::new();
    let mut current = ty;
    while let Ty::Array(array) = current {
        if let Some(len) = (SvRange {
            left: array.left,
            right: array.right,
        })
        .len()
        {
            unpacked.push(len.to_string());
        }
        current = &array.element;
    }
    let mut packed = Vec::new();
    if let Ty::Packed(p) = current {
        collect_packed_dim_sizes(p, &mut packed);
    }
    (packed, unpacked)
}

fn collect_packed_dim_sizes(packed: &Packed, out: &mut Vec<String>) {
    match &packed.shape {
        Shape::Scalar => {}
        Shape::Vector { .. } => {
            if packed.width > 0 {
                out.push(packed.width.to_string());
            }
        }
        Shape::Array {
            left,
            right,
            element,
        } => {
            if let Some(len) = (SvRange {
                left: *left,
                right: *right,
            })
            .len()
            {
                out.push(len.to_string());
            }
            collect_packed_dim_sizes(element, out);
        }
        Shape::Struct(_) | Shape::Enum(_) => {
            if packed.width > 1 {
                out.push(packed.width.to_string());
            }
        }
    }
}

fn collect_packed_ranges(packed: &Packed, out: &mut Vec<String>) {
    match &packed.shape {
        Shape::Scalar => {}
        Shape::Vector { left, right } => {
            out.push(format!("[{left}:{right}]"));
        }
        Shape::Array {
            left,
            right,
            element,
        } => {
            out.push(format!("[{left}:{right}]"));
            collect_packed_ranges(element, out);
        }
        Shape::Struct(_) | Shape::Enum(_) => {
            if packed.width > 1 {
                out.push(format!("[{}:0]", packed.width - 1));
            }
        }
    }
}

fn collect_base_type_texts<'a>(hir: &Hir, ty: &Type, origins: &'a Origins, out: &mut Vec<&'a str>) {
    match &ty.kind {
        TypeKind::Named(expr) | TypeKind::TypeOf(expr) => {
            out.push(origins.slice(hir[*expr].span));
        }
        TypeKind::Struct { fields, .. } => {
            for field in fields {
                collect_type_texts(hir, &field.ty, origins, out);
            }
        }
        TypeKind::Enum(enum_id) => {
            collect_type_texts(hir, &hir[*enum_id].base, origins, out);
        }
        TypeKind::Implicit { .. }
        | TypeKind::Builtin { .. }
        | TypeKind::Matched { .. }
        | TypeKind::Opaque(_) => {}
    }
}

fn collect_type_texts<'a>(hir: &Hir, ty: &Type, origins: &'a Origins, out: &mut Vec<&'a str>) {
    for dimension in &ty.dims {
        for expression in dimension_expressions(dimension) {
            out.push(origins.slice(hir[expression].span));
        }
    }
    collect_base_type_texts(hir, ty, origins, out);
}

fn port_base_type_is_parameter_dependent(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
    dependent_names: &HashSet<String>,
) -> bool {
    if dependent_names.is_empty() {
        return false;
    }
    let mut texts = Vec::new();
    collect_base_type_texts(hir, ty, origins, &mut texts);
    texts.into_iter().any(|text| {
        dependent_names
            .iter()
            .any(|parameter| contains_identifier(text, parameter))
    })
}

fn port_dims_use_any_identifier(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
    names: &HashSet<String>,
) -> bool {
    if names.is_empty() {
        return false;
    }
    ty.dims.iter().any(|dimension| {
        dimension_expressions(dimension).into_iter().any(|expr| {
            let text = origins.slice(hir[expr].span);
            names.iter().any(|name| contains_identifier(text, name))
        })
    })
}

fn port_type_is_parameter_dependent(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
    dependent_names: &HashSet<String>,
) -> bool {
    if dependent_names.is_empty() {
        return false;
    }
    let mut texts = Vec::new();
    collect_type_texts(hir, ty, origins, &mut texts);
    texts.into_iter().any(|text| {
        dependent_names
            .iter()
            .any(|parameter| contains_identifier(text, parameter))
    })
}

fn dimension_expressions(dimension: &Dim) -> Vec<ExprId> {
    match dimension {
        Dim::Range(left, right) => vec![*left, *right],
        Dim::Single(index) => vec![*index],
        Dim::Empty | Dim::Wildcard => Vec::new(),
    }
}

fn contains_identifier(text: &str, identifier: &str) -> bool {
    text.match_indices(identifier).any(|(start, _)| {
        let end = start + identifier.len();
        let is_identifier_byte =
            |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$';
        let left_boundary = start == 0 || !is_identifier_byte(text.as_bytes()[start - 1]);
        let right_boundary = end == text.len() || !is_identifier_byte(text.as_bytes()[end]);
        left_boundary && right_boundary
    })
}

pub(crate) fn sv_type(ty: &Ty) -> SvType {
    match ty {
        Ty::Packed(packed) => packed_sv_type(packed),
        Ty::Array(array) => {
            let range = SvRange {
                left: array.left,
                right: array.right,
            };
            let Some(size) = range.len() else {
                return SvType::Unknown;
            };
            SvType::Array {
                size,
                range,
                packed: false,
                element: Box::new(sv_type(&array.element)),
            }
        }
        _ => SvType::Unknown,
    }
}

fn packed_sv_type(packed: &Packed) -> SvType {
    match &packed.shape {
        Shape::Scalar => SvType::Bits {
            width: packed.width,
            range: None,
        },
        Shape::Vector { left, right } => SvType::Bits {
            width: packed.width,
            range: Some(SvRange {
                left: *left,
                right: *right,
            }),
        },
        Shape::Array {
            left,
            right,
            element,
        } => {
            let range = SvRange {
                left: *left,
                right: *right,
            };
            let Some(size) = range.len() else {
                return SvType::Unknown;
            };
            SvType::Array {
                size,
                range,
                packed: true,
                element: Box::new(packed_sv_type(element)),
            }
        }
        Shape::Struct(struct_ty) if !struct_ty.union && !struct_ty.members.is_empty() => {
            SvType::Struct {
                name: struct_ty.name.as_deref().map(str::to_owned),
                width: packed.width,
                members: struct_ty
                    .members
                    .iter()
                    .map(|member| (member.name.to_string(), sv_type(&member.ty)))
                    .collect(),
            }
        }
        Shape::Enum(enum_ty) => packed_sv_type(&enum_ty.base),
        Shape::Struct(_) => SvType::Bits {
            width: packed.width,
            range: (packed.width > 1).then(|| SvRange {
                left: i64::from(packed.width) - 1,
                right: 0,
            }),
        },
    }
}

pub(crate) fn ty_is_signed(ty: &Ty) -> bool {
    match ty {
        Ty::Packed(packed) => packed.signed,
        Ty::Array(array) => ty_is_signed(&array.element),
        _ => false,
    }
}

fn sv_bits(value: &Value) -> Option<SvBits> {
    let value = value.bits()?;
    if value.has_unknown() {
        return None;
    }
    Some(SvBits {
        bits: (0..value.width())
            .map(|index| value.bit(index) == Bit::One)
            .collect(),
        signed: value.is_signed(),
    })
}

fn is_known_module_diagnostic(
    diagnostic: &AstDiagnostic,
    origins: &Origins,
    options: &SvOptions,
) -> bool {
    if diagnostic.code.as_str() != "unknown-definition" {
        return false;
    }
    let name = origins
        .slice(diagnostic.at)
        .trim()
        .trim_start_matches('\\')
        .trim_end();
    options.known_modules.iter().any(|known| known == name)
}

fn push_converted_diagnostic(
    diagnostic: AstDiagnostic,
    origins: &Origins,
    source_by_path: &HashMap<PathBuf, FileId>,
    fallback: FileId,
    skip_files: &HashSet<FileId>,
    diagnostics: &mut Vec<Diagnostic>,
    diagnostic_fixes: &mut Vec<SvDiagnosticFix>,
) {
    let mut converted = convert_diagnostic(&diagnostic, origins, source_by_path, fallback);
    if skip_files.contains(&converted.file) {
        return;
    }
    converted
        .labels
        .retain(|label| !skip_files.contains(&label.file));
    if let Some(fix) = extract_diagnostic_fix(&diagnostic, &converted, origins, source_by_path)
        && fix
            .edits
            .iter()
            .all(|edit| !skip_files.contains(&edit.file))
    {
        diagnostic_fixes.push(fix);
    }
    diagnostics.push(converted);
}

fn extract_diagnostic_fix(
    diagnostic: &AstDiagnostic,
    converted: &Diagnostic,
    origins: &Origins,
    source_by_path: &HashMap<PathBuf, FileId>,
) -> Option<SvDiagnosticFix> {
    if diagnostic.fix.is_empty() {
        return None;
    }
    let mut edits = Vec::with_capacity(diagnostic.fix.len());
    for edit in &diagnostic.fix {
        let (file, range) = exact_source_location(edit.at, origins, source_by_path)?;
        edits.push(SvTextEdit {
            file,
            range,
            replacement: edit.text.clone(),
        });
    }
    Some(SvDiagnosticFix {
        code: converted.code,
        file: converted.file,
        range: converted.range,
        message: converted.message.clone(),
        edits,
    })
}

fn exact_source_location(
    span: Span,
    origins: &Origins,
    source_by_path: &HashMap<PathBuf, FileId>,
) -> Option<(FileId, TextRange)> {
    if origins.placed_by(span.src_id).is_some() || span.start > span.end {
        return None;
    }
    let path = origins.path(span.src_id)?;
    let &file = source_by_path.get(&clean(path))?;
    Some((
        file,
        TextRange::new(TextSize::from(span.start), TextSize::from(span.end)),
    ))
}

fn convert_diagnostic(
    diagnostic: &AstDiagnostic,
    origins: &Origins,
    source_by_path: &HashMap<PathBuf, FileId>,
    fallback: FileId,
) -> Diagnostic {
    let severity = match diagnostic.severity {
        AstSeverity::Error => Severity::Error,
        AstSeverity::Warning => Severity::Warning,
        AstSeverity::Note => Severity::Info,
    };
    let (file, range) = source_location(diagnostic.at, origins, source_by_path, fallback);
    let labels = diagnostic
        .labels
        .iter()
        .map(|label| {
            let (file, range) = source_location(label.at, origins, source_by_path, fallback);
            Label {
                file,
                range,
                message: label.message.clone(),
            }
        })
        .collect();
    let mut notes = diagnostic.notes.clone();
    notes.extend(diagnostic.help.iter().cloned());
    if let Some(label) = &diagnostic.label {
        notes.push(label.clone());
    }
    Diagnostic {
        severity,
        code: diagnostic.code.as_str(),
        message: diagnostic.message.clone(),
        file,
        range,
        labels,
        notes,
        origin: Origin::SystemVerilog,
    }
}

fn source_location(
    span: Span,
    origins: &Origins,
    source_by_path: &HashMap<PathBuf, FileId>,
    fallback: FileId,
) -> (FileId, TextRange) {
    let span = origins.reported_at(span);
    if let Some(path) = origins.path(span.src_id)
        && let Some(&file) = source_by_path.get(&clean(path))
    {
        return (
            file,
            TextRange::new(TextSize::from(span.start), TextSize::from(span.end)),
        );
    }
    if let Some(included_from) = origins.included_from(span.src_id) {
        return source_location(included_from, origins, source_by_path, fallback);
    }
    (fallback, TextRange::empty(TextSize::from(0)))
}

pub(crate) struct OverlayReader {
    files: HashMap<PathBuf, String>,
}

impl OverlayReader {
    pub(crate) fn new<'a>(sources: impl Iterator<Item = &'a SvSource>) -> Self {
        Self {
            files: sources
                .map(|source| (clean(&source.path), source.text.clone()))
                .collect(),
        }
    }
}

impl Reader for OverlayReader {
    fn exists(&self, path: &Path) -> bool {
        self.files.contains_key(&clean(path)) || Disk.exists(path)
    }

    fn read(&self, path: &Path) -> io::Result<String> {
        self.files
            .get(&clean(path))
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| Disk.read(path))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_diagnostics::FileId;

    use super::{SvOptions, SvSource, analyze, debug_tree, format_result};

    #[test]
    fn debug_tree_formats_syntax_tree() {
        let text = "module top(input logic clk); endmodule\n";
        assert!(debug_tree("top.sv", text).contains("MODULE_DECL"));
    }

    #[test]
    fn uses_in_memory_header_sources_for_includes() {
        let source = SvSource {
            file: FileId(1),
            path: PathBuf::from("src/top.sv"),
            text: "`include \"defs.svh\"\nmodule top(output logic [`WIDTH-1:0] data); assign data = '0; endmodule\n"
                .to_owned(),
        };
        let header = SvSource {
            file: FileId(2),
            path: PathBuf::from("src/defs.svh"),
            text: "`define WIDTH 8\n".to_owned(),
        };

        let result = analyze(&[source], &[header], &SvOptions::default());

        assert!(result.diagnostics.is_empty(), "{:#?}", result.diagnostics);
    }

    #[test]
    fn converts_formatter_refusals_to_plain_errors() {
        let refusal = astli::fmt::Refusal {
            offset: 4,
            reason: astli::fmt::Reason::Tokens,
        };

        assert_eq!(
            format_result(Err(refusal)).unwrap_err(),
            "formatting would change the tokens here"
        );
    }
}
