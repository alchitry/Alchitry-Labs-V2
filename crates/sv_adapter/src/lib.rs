mod discover;
mod instrument;
mod probe;
mod signals;
mod structure;

pub use discover::{
    LucidStubSpec, REQUIRED_PARAM_SENTINEL, SvLucidInstantiation, SvRootOverride,
    discover_lucid_instantiations,
};
pub use instrument::{
    StagedSvFile, SvInstrumentPlanSpec, SvInstrumentationPlan, SvResolvedSignal, SvTapRequest,
    SvTopGlueContext, apply_sv_instrumentation, plan_sv_instrumentation,
};
pub use probe::{SvLocalProbeKind, SvProbeHit, SvProbeSite, resolve_sv_probe_at_offset};
pub use signals::{
    SvElaboratedChild, SvElaboratedModule, SvElaborationSession, SvSignalInfo, SvSignalKind,
    extract_sv_module_signals,
};
pub use structure::{SvInstanceSummary, SvModuleSummary, extract_module_summaries};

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
    lint::{Config, Level, Waivers, lint},
    parse::{SyntaxTree, parse_expanded},
    preproc::{Build, Session},
    sema::{
        Bit, Design, Dim, Elaboration, ExprId, Hierarchy, Hir, Packed, ParameterValue, PortEntry,
        Resolution, ScopeKind, Shape, SiteKind, Sites, SymbolKind, SymbolRef, Ty, Type, Value,
    },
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
}

impl Default for SvOptions {
    fn default() -> Self {
        Self {
            lint: true,
            known_modules: Vec::new(),
            skip_diagnostics_files: HashSet::new(),
            testbench_files: HashSet::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SvAnalysis {
    pub diagnostics: Vec<Diagnostic>,
    pub modules: Vec<SvModule>,
    pub occurrences: Vec<SvOccurrence>,
    pub probe_sites: Vec<SvProbeSite>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SvSymbolKey {
    Module(String),
    Port(String, String),
    Param(String, String),
    Local(FileId, TextRange),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvOccurrence {
    pub file: FileId,
    pub range: TextRange,
    pub key: SvSymbolKey,
    pub decl: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvModule {
    pub name: String,
    pub file: FileId,
    pub name_range: TextRange,
    pub params: Vec<SvParam>,
    pub ports: Vec<SvPort>,
    pub interface_ports: Vec<String>,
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvDirection {
    Input,
    Output,
    InOut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SvType {
    Bits(u32),
    Array(u32, Box<SvType>),
    Unknown,
}

pub fn analyze(sources: &[SvSource], headers: &[SvSource], options: &SvOptions) -> SvAnalysis {
    let fallback = sources.first().or_else(|| headers.first());
    match catch_unwind(AssertUnwindSafe(|| {
        analyze_inner(sources, headers, options)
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
        if token.kind == astli::syntax::SyntaxKind::EOF {
            continue;
        }
        let _ = writeln!(out, "{:?} {:?}", token.kind, token.text(text));
    }
    out
}

/// Returns `true` when `text` contains a `$finish(0)` call (including sized/unbased zero literals
/// such as `$finish('0)` or `$finish(32'd0)`), ignoring comments and string literals.
pub fn has_silent_finish(text: &str) -> bool {
    use astli::syntax::SyntaxKind;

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
    if clean.is_empty() {
        return false;
    }
    if clean == "'0" {
        return true;
    }
    if let Some((_, digits)) = clean.split_once('\'') {
        let digits = digits.strip_prefix(['s', 'S']).unwrap_or(digits);
        let digits = digits
            .strip_prefix(['b', 'B', 'o', 'O', 'd', 'D', 'h', 'H'])
            .unwrap_or(digits);
        return !digits.is_empty() && digits.chars().all(|ch| ch == '0');
    }
    clean.chars().all(|ch| ch == '0')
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

fn analyze_inner(sources: &[SvSource], headers: &[SvSource], options: &SvOptions) -> SvAnalysis {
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
    let mut hirs = Vec::with_capacity(source_files.len());
    for (source, (_, file)) in sources.iter().zip(&source_files) {
        let skip_diagnostics = options.skip_diagnostics_files.contains(&source.file);
        let expanded = session.expand(*file);
        if !skip_diagnostics {
            for diagnostic in expanded.diagnostics {
                if !is_known_module_diagnostic(&diagnostic, session.origins(), options) {
                    diagnostics.push(convert_diagnostic(
                        diagnostic,
                        session.origins(),
                        &source_by_path,
                        source.file,
                    ));
                }
            }
        }

        let parsed = parse_expanded(&session, &expanded.tokens);
        if !skip_diagnostics {
            for diagnostic in parsed.diagnostics.iter().cloned() {
                if !is_known_module_diagnostic(&diagnostic, session.origins(), options) {
                    diagnostics.push(convert_diagnostic(
                        diagnostic,
                        session.origins(),
                        &source_by_path,
                        source.file,
                    ));
                }
            }
        }
        hirs.push(Arc::new(astli::sema::lower(&parsed)));
    }
    let design = Arc::new(Design::new(hirs));
    let elaboration = Elaboration::new(Arc::clone(&design));
    for (index, (file, _)) in design.files().enumerate() {
        let fallback = sources.get(index).map_or(FileId(0), |source| source.file);
        if options.skip_diagnostics_files.contains(&fallback) {
            continue;
        }
        for diagnostic in astli::sema::check(&elaboration, file, None) {
            if !is_known_module_diagnostic(&diagnostic, session.origins(), options) {
                diagnostics.push(convert_diagnostic(
                    diagnostic,
                    session.origins(),
                    &source_by_path,
                    fallback,
                ));
            }
        }
    }
    let adapter_file_ids: Vec<_> = source_files.iter().map(|(file, _)| *file).collect();
    let modules = extract_modules(
        &design,
        &elaboration,
        session.origins(),
        &adapter_file_ids,
        &source_by_path,
    );
    let occurrences = extract_occurrences(
        &design,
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
        for source in sources {
            if options.skip_diagnostics_files.contains(&source.file) {
                continue;
            }
            let tree = SyntaxTree::parse(source.path.clone(), source.text.clone());
            let origins = tree.origins();
            let (waivers, invalid_waivers) = Waivers::read(&tree);
            for diagnostic in invalid_waivers {
                diagnostics.push(convert_diagnostic(
                    diagnostic,
                    origins,
                    &source_by_path,
                    source.file,
                ));
            }
            let active_config = if options.testbench_files.contains(&source.file) {
                &testbench_config
            } else {
                &config
            };
            for diagnostic in lint(&tree, &waivers, active_config) {
                diagnostics.push(convert_diagnostic(
                    diagnostic,
                    origins,
                    &source_by_path,
                    source.file,
                ));
            }
        }
    }

    sort_and_dedup(&mut diagnostics, |file| {
        paths_by_id.get(&file).cloned().unwrap_or_default()
    });
    SvAnalysis {
        diagnostics,
        modules,
        occurrences,
        probe_sites,
    }
}

pub fn format(path: &Path, text: &str) -> Result<String, String> {
    let tree = SyntaxTree::parse(path.to_owned(), text.to_owned());
    format_result(astli::fmt::format(&tree, &Default::default()))
}

fn format_result(result: Result<String, astli::fmt::Refusal>) -> Result<String, String> {
    result.map_err(|refusal| refusal.to_string())
}

fn extract_occurrences(
    design: &Design,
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
                    let name = match definition {
                        Some(symbol) => {
                            match symbol_key(design, symbol, origins, source_by_path, text_by_path)
                            {
                                Some(SvSymbolKey::Module(name)) => name,
                                _ => continue 'sites,
                            }
                        }
                        None => {
                            let SymbolKind::Instance(instance) = &hir[instance].kind else {
                                continue 'sites;
                            };
                            instance.definition.text.to_string()
                        }
                    };
                    Some((SvSymbolKey::Module(name), false))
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
                _ => None,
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

fn symbol_key(
    design: &Design,
    symbol_ref: SymbolRef,
    origins: &Origins,
    source_by_path: &HashMap<PathBuf, FileId>,
    text_by_path: &HashMap<PathBuf, &str>,
) -> Option<SvSymbolKey> {
    let symbol = design.symbol(symbol_ref);
    let name = symbol.name.text.to_string();
    match &symbol.kind {
        SymbolKind::Definition { .. } => Some(SvSymbolKey::Module(name)),
        SymbolKind::Port(_) => enclosing_definition_name(design, symbol_ref)
            .map(|module| SvSymbolKey::Port(module, name)),
        SymbolKind::Parameter(_) => enclosing_definition_name(design, symbol_ref)
            .map(|module| SvSymbolKey::Param(module, name)),
        _ => occurrence_location(
            origins.spelled(symbol.name.span),
            &name,
            origins,
            source_by_path,
            text_by_path,
        )
        .map(|(file, range)| SvSymbolKey::Local(file, range)),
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

fn extract_modules(
    design: &Design,
    elaboration: &Elaboration,
    origins: &Origins,
    source_files: &[FileId],
    source_by_path: &HashMap<PathBuf, FileId>,
) -> Vec<SvModule> {
    let mut bodies = Vec::new();
    let mut parameter_dependent_ports = HashSet::new();
    let mut port_dimensions = HashMap::new();
    let mut port_ranges = HashMap::new();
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
                parameters, ports, ..
            } = &design.symbol(symbol_ref).kind
            else {
                continue;
            };
            if let Some(body) = elaboration.body(symbol_ref) {
                bodies.push(body);
            }

            let parameter_names: Vec<_> = parameters
                .iter()
                .filter(|&&parameter| {
                    !matches!(
                        &hir[parameter].kind,
                        SymbolKind::Parameter(param) if param.is_local()
                    )
                })
                .map(|&parameter| hir[parameter].name.text.as_ref())
                .collect();
            let definition_name = design.symbol(symbol_ref).name.text.to_string();
            for &port_id in ports {
                let SymbolKind::Port(port) = &hir[port_id].kind else {
                    continue;
                };
                let key = (
                    file.index(),
                    definition_name.clone(),
                    hir[port_id].name.text.to_string(),
                );
                port_dimensions.insert(
                    key.clone(),
                    sv_port_dimensions(hir, &port.ty, origins).unwrap_or_default(),
                );
                port_ranges.insert(key.clone(), sv_port_ranges(hir, &port.ty, origins));
                if port_type_is_parameter_dependent(hir, &port.ty, origins, &parameter_names) {
                    parameter_dependent_ports.insert(key);
                }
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
            let params = definition
                .parameters
                .into_iter()
                .map(|parameter| {
                    let is_type = matches!(parameter.value, ParameterValue::Type(_));
                    let (has_default, default) = match parameter.value {
                        ParameterValue::Value { value, .. } => {
                            let bits = sv_bits(&value);
                            (parameter.default && bits.is_some(), bits)
                        }
                        ParameterValue::Type(ty) => (!matches!(ty, Ty::Unknown), None),
                    };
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
                    PortEntry::Interface { name, .. } => {
                        interface_ports.push(name.into());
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
                        let param_dependent = parameter_dependent_ports.contains(&key);
                        let (elab_packed, elab_unpacked) = elaborated_ty_ranges(&ty);
                        let (packed_ranges, unpacked_ranges) = if !param_dependent
                            && (!elab_packed.is_empty() || !elab_unpacked.is_empty())
                        {
                            (elab_packed, elab_unpacked)
                        } else {
                            let (mut packed, mut unpacked, packed_complete, unpacked_complete) =
                                port_ranges.get(&key).cloned().unwrap_or((
                                    Vec::new(),
                                    Vec::new(),
                                    true,
                                    true,
                                ));
                            if packed_complete && packed.len() < elab_packed.len() {
                                packed.extend_from_slice(&elab_packed[packed.len()..]);
                            }
                            if unpacked_complete && unpacked.len() < elab_unpacked.len() {
                                unpacked.extend_from_slice(&elab_unpacked[unpacked.len()..]);
                            }
                            (packed, unpacked)
                        };
                        ports.push(SvPort {
                            param_dependent,
                            name: name.into(),
                            direction: match direction {
                                Some("input") => SvDirection::Input,
                                Some("output") => SvDirection::Output,
                                _ => SvDirection::InOut,
                            },
                            signed: ty_is_signed(&ty),
                            ty: sv_type(&ty),
                            dims: port_dimensions.get(&key).cloned().unwrap_or_default(),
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

fn sv_port_dimensions(hir: &Hir, ty: &Type, origins: &Origins) -> Option<Vec<String>> {
    let packed = ty.packed.min(ty.dims.len());
    ty.dims[packed..]
        .iter()
        .chain(&ty.dims[..packed])
        .map(|dimension| match dimension {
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
        })
        .collect()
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

fn elaborated_ty_ranges(ty: &Ty) -> (Vec<String>, Vec<String>) {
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

fn port_type_is_parameter_dependent(
    hir: &Hir,
    ty: &Type,
    origins: &Origins,
    parameter_names: &[&str],
) -> bool {
    ty.dims.iter().any(|dimension| {
        dimension_expressions(dimension)
            .into_iter()
            .any(|expression| {
                let text = origins.slice(hir[expression].span);
                parameter_names
                    .iter()
                    .any(|parameter| contains_identifier(text, parameter))
            })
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

fn sv_type(ty: &Ty) -> SvType {
    match ty {
        Ty::Packed(packed) => packed_sv_type(packed),
        Ty::Array(array) => {
            let Some(length) = array
                .left
                .abs_diff(array.right)
                .checked_add(1)
                .and_then(|length| u32::try_from(length).ok())
            else {
                return SvType::Unknown;
            };
            SvType::Array(length, Box::new(sv_type(&array.element)))
        }
        _ => SvType::Unknown,
    }
}

fn packed_sv_type(packed: &Packed) -> SvType {
    match &packed.shape {
        Shape::Array {
            left,
            right,
            element,
        } => {
            let Some(length) = left
                .abs_diff(*right)
                .checked_add(1)
                .and_then(|length| u32::try_from(length).ok())
            else {
                return SvType::Unknown;
            };
            SvType::Array(length, Box::new(packed_sv_type(element)))
        }
        _ => SvType::Bits(packed.width),
    }
}

fn ty_is_signed(ty: &Ty) -> bool {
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

fn convert_diagnostic(
    diagnostic: AstDiagnostic,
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
        .into_iter()
        .map(|label| {
            let (file, range) = source_location(label.at, origins, source_by_path, fallback);
            Label {
                file,
                range,
                message: label.message,
            }
        })
        .collect();
    let mut notes = diagnostic.notes;
    notes.extend(diagnostic.help);
    if let Some(label) = diagnostic.label {
        notes.push(label);
    }
    Diagnostic {
        severity,
        code: diagnostic.code.as_str(),
        message: diagnostic.message,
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

struct OverlayReader {
    files: HashMap<PathBuf, String>,
}

impl OverlayReader {
    fn new<'a>(sources: impl Iterator<Item = &'a SvSource>) -> Self {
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
            text: "`include \"defs.svh\"\nmodule top; logic [`WIDTH-1:0] data; endmodule\n"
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
