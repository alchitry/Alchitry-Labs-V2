mod code_actions;
mod completion;
mod discover;
mod editor;
mod hover;
mod instrument;
mod library;
mod lint_cache;
mod occurrences;
mod ports;
mod probe;
mod signals;
mod structure;
mod sv_waveform;
mod syntax_util;

pub use code_actions::{
    SvCaseEditInfo, SvCodeActionFacts, SvDeclRemovalInfo, SvDeclRemovalKind, SvInstanceEditInfo,
    SvModuleScopeInfo, extract_sv_code_action_facts, sv_always_comb_replacement_range,
    sv_attribute_anchor_offset,
};
pub use completion::{
    SV_ATTRIBUTES, SV_SYSTEM_FUNCTIONS, SvAttributeDoc, SvCompletionContext, SvCompletionIndex,
    SvCompletionItem, SvCompletionKind, SvExternalModuleCompletion, SvSystemFunctionDoc,
    sv_attribute_doc, sv_completion_uses_semantic_session, sv_completions,
    sv_completions_with_index, sv_completions_with_index_and_session, sv_system_function_doc,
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
pub use lint_cache::SvLintCache;
pub use occurrences::{SvLocalKind, SvOccurrence, SvSymbolKey};
pub(crate) use occurrences::{
    enclosing_definition_name, occurrence_location, unresolved_formal_side,
};
pub use ports::{SvBits, SvDirection, SvInterfacePort, SvModule, SvParam, SvPort, SvRange, SvType};
pub(crate) use ports::{
    elaborated_ty_ranges, extract_interface_port_type, parse_interface_port_type, sv_bits,
    sv_direction, sv_type, ty_is_signed,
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
pub use sv_waveform::{
    SvParamOverride, SvWaveformDecl, SvWaveformEnum, SvWaveformInstance, SvWaveformModuleInfo,
    extract_dumpfile_path, extract_dumpfile_path_with_config, extract_sv_instance_param_overrides,
    extract_sv_waveform_index, has_dump_calls, has_dump_calls_with_config,
};

pub use alchitry_diagnostics::synthetic_files::{LUCID_MONO_GEN_PREFIX, LUCID_MONO_INSTANCE_NAME};

/// Returns all module names declared in `text` via `astli` syntax parsing.
pub fn extract_module_names(path: &Path, text: &str) -> Vec<String> {
    extract_module_summaries(path, text)
        .into_iter()
        .map(|m| m.name)
        .collect()
}

use std::{
    collections::{HashMap, HashSet},
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::Arc,
};

use alchitry_diagnostics::{Diagnostic, FileId, Label, Origin, Severity, sort_and_dedup};
use astli::{
    lint::{Config, Level, Linter},
    parse::{SyntaxTree, parse_expanded},
    preproc::{Build, Session},
    sema::{BodyId, Built, Design, Elaboration, ScopeKind, SymbolKind, SymbolRef},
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

fn analyze_inner(
    sources: &[SvSource],
    headers: &[SvSource],
    options: &SvOptions,
    lint_cache: Option<&mut SvLintCache>,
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

    let modules = ports::extract_modules(
        &design,
        &elaboration,
        session.origins(),
        &adapter_file_ids,
        &source_by_path,
    );
    let occurrences = occurrences::extract_occurrences(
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

        let waivers_by_index = lint_cache::run_cached_tree_lints(
            sources,
            options,
            &source_by_path,
            &config,
            &testbench_config,
            lint_cache,
            &mut diagnostics,
            &mut diagnostic_fixes,
        );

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

pub(crate) fn extract_diagnostic_fix(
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

pub(crate) fn convert_diagnostic(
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

pub(crate) fn source_location(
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
