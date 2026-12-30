use std::{
    collections::{HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::Arc,
};

use alchitry_diagnostics::FileId;
use astli::{
    parse::{SyntaxTree, parse_expanded},
    preproc::{Build, Session},
    sema::{
        BodyId, ChildEntry, Design, Elaboration, EntryKind, Hierarchy, Member, Packed,
        ParameterValue, ScopeKind, Shape, SymbolKind, TopSetting, Ty, Type, TypeKind,
    },
    syntax::{
        SyntaxKind, SyntaxToken,
        ast::{self, AstNode},
    },
    text::{Origins, clean},
};
use text_size::{TextRange, TextSize};

use crate::{LucidStubSpec, OverlayReader, SvBits, SvSource, sv_bits};

/// Signal category for SystemVerilog / Verilog ports, nets, and variables.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SvSignalKind {
    Input,
    Output,
    InOut,
    Wire,
    Reg,
    Logic,
}

impl SvSignalKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Input => "in",
            Self::Output => "out",
            Self::InOut => "inout",
            Self::Wire => "wire",
            Self::Reg => "reg",
            Self::Logic => "logic",
        }
    }
}

/// Probeable SystemVerilog signal metadata resolved in an elaborated module context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvSignalInfo {
    pub name: String,
    pub kind: SvSignalKind,
    /// Exact total bit width when elaborated (e.g. `8` for `logic [7:0]`, `32` for `logic [3:0][7:0]`).
    /// `None` when symbolic / parameter-dependent and unresolved.
    pub width_bits: Option<u32>,
    /// Human-readable width label (e.g. `"[8]"`, `"[4][8]"`, `"<state_t>"`, `"[?]"`).
    /// `None` for 1-bit scalars.
    pub width_label: Option<String>,
    pub signed: bool,
}

/// One elaborated child inside a SystemVerilog module (either an instance or a generate block).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SvElaboratedChild {
    Instance {
        instance_name: String,
        module_name: String,
        dims: Option<Vec<(i64, i64)>>,
        instantiation_file: Option<FileId>,
        instantiation_range: TextRange,
        definition_file: Option<FileId>,
        definition_range: TextRange,
        signals: Vec<SvSignalInfo>,
        children: Vec<SvElaboratedChild>,
        /// Evaluated parameter overrides passed to a Lucid stub (when `is_lucid_stub` is true).
        lucid_params: Vec<(String, SvBits)>,
        is_lucid_stub: bool,
    },
    GenerateBlock {
        label: String,
        children: Vec<SvElaboratedChild>,
    },
}

/// Result of elaborating a single SV module with concrete incoming parameter overrides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvElaboratedModule {
    pub name: String,
    pub definition_file: Option<FileId>,
    pub definition_range: TextRange,
    pub signals: Vec<SvSignalInfo>,
    pub children: Vec<SvElaboratedChild>,
}

/// Reusable `astli` elaboration session for walking mixed `SV <-> Lucid` hierarchies
/// without re-parsing SV sources at each boundary.
pub struct SvElaborationSession {
    origins: Origins,
    design: Arc<Design>,
    elaboration: Elaboration,
    source_by_path: HashMap<PathBuf, FileId>,
    adapter_file_ids: Vec<FileId>,
    stub_file_index: Option<usize>,
    stub_names: HashSet<String>,
}

impl SvElaborationSession {
    /// Builds a reusable elaboration session over non-test SV sources, headers, and Lucid stubs.
    /// Returns `None` if there are no SV sources or if `astli` panics.
    pub fn new(
        sources: &[SvSource],
        headers: &[SvSource],
        lucid_stubs: &[LucidStubSpec],
    ) -> Option<Self> {
        if sources.is_empty() {
            return None;
        }
        catch_unwind(AssertUnwindSafe(|| {
            Self::new_inner(sources, headers, lucid_stubs)
        }))
        .ok()
    }

    fn new_inner(
        sources: &[SvSource],
        headers: &[SvSource],
        lucid_stubs: &[LucidStubSpec],
    ) -> Self {
        let mut all_sources = sources.to_vec();
        let stub_names: HashSet<String> = lucid_stubs.iter().map(|s| s.name.clone()).collect();
        let stub_file_index = if lucid_stubs.is_empty() {
            None
        } else {
            let mut stub_text = String::new();
            for stub in lucid_stubs {
                stub_text.push_str("module ");
                stub_text.push_str(&stub.name);
                if !stub.params.is_empty() {
                    stub_text.push_str(" #(\n");
                    for (idx, (pname, default_expr)) in stub.params.iter().enumerate() {
                        let comma = if idx + 1 < stub.params.len() { "," } else { "" };
                        stub_text
                            .push_str(&format!("    parameter {pname} = {default_expr}{comma}\n"));
                    }
                    stub_text.push(')');
                }
                stub_text.push_str(" ();\nendmodule\n\n");
            }
            let idx = all_sources.len();
            all_sources.push(SvSource {
                file: FileId(u32::MAX - 2),
                path: PathBuf::from("__alchitry_lucid_stubs.sv"),
                text: stub_text,
            });
            Some(idx)
        };

        let source_by_path: HashMap<PathBuf, FileId> = sources
            .iter()
            .chain(headers)
            .map(|s| (clean(&s.path), s.file))
            .collect();
        let adapter_file_ids: Vec<FileId> = all_sources.iter().map(|s| s.file).collect();

        let reader = OverlayReader::new(all_sources.iter().chain(headers));
        let mut build = Build::new().include_files(
            all_sources
                .iter()
                .chain(headers)
                .map(|s| s.path.clone())
                .collect::<Vec<_>>(),
        );
        let mut include_dirs = Vec::new();
        for source in all_sources.iter().chain(headers) {
            if let Some(parent) = source.path.parent()
                && !parent.as_os_str().is_empty()
            {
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
        let session_files: Vec<_> = all_sources
            .iter()
            .map(|source| session.add(source.path.clone(), source.text.clone()))
            .collect();

        let mut hirs = Vec::with_capacity(session_files.len());
        for file in &session_files {
            let expanded = session.expand(*file);
            let parsed = parse_expanded(&session, &expanded.tokens);
            hirs.push(Arc::new(astli::sema::lower(&parsed)));
        }
        let origins = session.into_origins();
        let design = Arc::new(Design::new(hirs));
        let elaboration = Elaboration::new(Arc::clone(&design));

        Self {
            origins,
            design,
            elaboration,
            source_by_path,
            adapter_file_ids,
            stub_file_index,
            stub_names,
        }
    }

    /// Elaborates `module_name` with optional concrete scalar SV literal parameter overrides.
    /// Falls back gracefully to the module's default body if an override is unsupported by `top_with`.
    pub fn elaborate_module(
        &self,
        module_name: &str,
        param_overrides: &[(String, String)],
    ) -> Option<SvElaboratedModule> {
        catch_unwind(AssertUnwindSafe(|| {
            self.elaborate_module_inner(module_name, param_overrides)
        }))
        .ok()
        .flatten()
    }

    fn elaborate_module_inner(
        &self,
        module_name: &str,
        param_overrides: &[(String, String)],
    ) -> Option<SvElaboratedModule> {
        if self.stub_names.contains(module_name) {
            return None;
        }
        let def_ref = self.design.definition(module_name)?;
        if Some(def_ref.file.index()) == self.stub_file_index {
            return None;
        }

        let (root_body, used_fallback) = if param_overrides.is_empty() {
            (self.elaboration.body(def_ref)?, false)
        } else {
            let settings: Vec<(String, TopSetting)> = param_overrides
                .iter()
                .map(|(k, v)| (k.clone(), TopSetting::Literal(v.clone())))
                .collect();
            match self.elaboration.top_with(module_name, &settings) {
                Ok(body) => (body, false),
                Err(_) => {
                    // Try applying overrides one by one, skipping any non-literal/composite/local
                    // parameter so remaining scalar overrides still take effect.
                    let mut valid: Vec<(String, TopSetting)> = Vec::new();
                    for (k, v) in param_overrides {
                        let single = [(k.as_str(), TopSetting::Literal(v.clone()))];
                        if self.elaboration.top_with(module_name, &single).is_ok() {
                            valid.push((k.clone(), TopSetting::Literal(v.clone())));
                        }
                    }
                    if !valid.is_empty()
                        && let Ok(body) = self.elaboration.top_with(module_name, &valid)
                    {
                        (body, valid.len() != param_overrides.len())
                    } else {
                        (self.elaboration.body(def_ref)?, true)
                    }
                }
            }
        };

        let hierarchy = Hierarchy::new(&self.elaboration, &[root_body]);
        let &root_idx = hierarchy.tops.first()?;
        let body_entry = hierarchy.bodies.get(root_idx)?;
        let (definition_file, definition_range) = body_entry
            .definition
            .as_ref()
            .map(|def| self.span_to_location(def.at.0.index(), def.at.1))
            .unwrap_or((None, TextRange::empty(TextSize::from(0))));

        let signals = self.extract_body_signals(body_entry.body, used_fallback);
        let children = self.collect_children(&hierarchy, &body_entry.children, 0);

        Some(SvElaboratedModule {
            name: module_name.to_owned(),
            definition_file,
            definition_range,
            signals,
            children,
        })
    }

    fn collect_children(
        &self,
        hierarchy: &Hierarchy,
        entries: &[ChildEntry],
        depth: usize,
    ) -> Vec<SvElaboratedChild> {
        if depth > 32 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for entry in entries {
            match &entry.kind {
                EntryKind::Instance {
                    definition,
                    body,
                    dims,
                    at,
                    ..
                } => {
                    let (instantiation_file, instantiation_range) =
                        self.span_to_location(at.0.index(), at.1);
                    let is_lucid_stub = self.stub_names.contains(definition.as_ref());
                    let (definition_file, definition_range, signals, children, lucid_params) =
                        if let Some(body_idx) = body
                            && let Some(body_entry) = hierarchy.bodies.get(*body_idx)
                        {
                            if is_lucid_stub {
                                let mut params = Vec::new();
                                if let Some(def) = &body_entry.definition {
                                    for param in &def.parameters {
                                        if param.local || param.default {
                                            continue;
                                        }
                                        if let ParameterValue::Value { value, .. } = &param.value
                                            && let Some(bits) = sv_bits(value)
                                        {
                                            params.push((param.name.to_string(), bits));
                                        }
                                    }
                                }
                                (
                                    None,
                                    TextRange::empty(0.into()),
                                    Vec::new(),
                                    Vec::new(),
                                    params,
                                )
                            } else {
                                let (def_file, def_range) = body_entry
                                    .definition
                                    .as_ref()
                                    .map(|def| self.span_to_location(def.at.0.index(), def.at.1))
                                    .unwrap_or((None, TextRange::empty(0.into())));
                                let sigs = self.extract_body_signals(body_entry.body, false);
                                let kids = self.collect_children(
                                    hierarchy,
                                    &body_entry.children,
                                    depth + 1,
                                );
                                (def_file, def_range, sigs, kids, Vec::new())
                            }
                        } else {
                            (
                                None,
                                TextRange::empty(0.into()),
                                Vec::new(),
                                Vec::new(),
                                Vec::new(),
                            )
                        };

                    out.push(SvElaboratedChild::Instance {
                        instance_name: entry.name.to_string(),
                        module_name: definition.to_string(),
                        dims: dims.clone(),
                        instantiation_file,
                        instantiation_range,
                        definition_file,
                        definition_range,
                        signals,
                        children,
                        lucid_params,
                        is_lucid_stub,
                    });
                }
                EntryKind::Missing { definition, at } => {
                    let (instantiation_file, instantiation_range) =
                        self.span_to_location(at.0.index(), at.1);
                    out.push(SvElaboratedChild::Instance {
                        instance_name: entry.name.to_string(),
                        module_name: definition.to_string(),
                        dims: None,
                        instantiation_file,
                        instantiation_range,
                        definition_file: None,
                        definition_range: TextRange::empty(0.into()),
                        signals: Vec::new(),
                        children: Vec::new(),
                        lucid_params: Vec::new(),
                        is_lucid_stub: self.stub_names.contains(definition.as_ref()),
                    });
                }
                EntryKind::Block { children } => {
                    let nested = self.collect_children(hierarchy, children, depth + 1);
                    if !nested.is_empty() {
                        out.push(SvElaboratedChild::GenerateBlock {
                            label: entry.name.to_string(),
                            children: nested,
                        });
                    }
                }
                EntryKind::Gate { .. } | EntryKind::Undecided => {}
            }
        }
        out
    }

    fn extract_body_signals(
        &self,
        body: BodyId,
        mark_unknown_on_fallback: bool,
    ) -> Vec<SvSignalInfo> {
        let (file, scope) = self.elaboration.scope(body);
        if Some(file.index()) == self.stub_file_index {
            return Vec::new();
        }
        let hir = &self.design[file];
        if hir[scope].kind != ScopeKind::Definition {
            return Vec::new();
        }

        let mut signals = Vec::new();
        let mut seen = HashSet::new();

        for member in &hir[scope].members {
            let &Member::Declare(symbol_id) = member else {
                continue;
            };
            let sym = &hir[symbol_id];
            let name = sym.name.text.to_string();
            if name.is_empty() || !seen.insert(name.clone()) {
                continue;
            }

            let (kind, decl_ty) = match &sym.kind {
                SymbolKind::Port(port) => {
                    let kind = match port.direction {
                        Some(SyntaxKind::INPUT_KW) => SvSignalKind::Input,
                        Some(SyntaxKind::OUTPUT_KW) => SvSignalKind::Output,
                        Some(SyntaxKind::INOUT_KW) => SvSignalKind::InOut,
                        _ => SvSignalKind::Wire,
                    };
                    (kind, &port.ty)
                }
                SymbolKind::Net(data) => (SvSignalKind::Wire, &data.ty),
                SymbolKind::Variable(data) => {
                    let kind = match &data.ty.kind {
                        TypeKind::Builtin {
                            keyword: SyntaxKind::REG_KW,
                            ..
                        } => SvSignalKind::Reg,
                        _ => SvSignalKind::Logic,
                    };
                    (kind, &data.ty)
                }
                _ => continue,
            };

            let ty = self.elaboration.type_of(body, symbol_id);
            match &ty {
                Ty::Packed(packed) if packed.width > 0 => {
                    let width_bits = if mark_unknown_on_fallback && !decl_ty.dims.is_empty() {
                        None
                    } else {
                        Some(packed.width)
                    };
                    let width_label = if width_bits.is_none() {
                        Some("[?]".to_owned())
                    } else {
                        format_packed_width_label(packed)
                    };
                    signals.push(SvSignalInfo {
                        name,
                        kind,
                        width_bits,
                        width_label,
                        signed: packed.signed,
                    });
                }
                Ty::Unknown if is_syntactically_packed_integral(decl_ty) => {
                    signals.push(SvSignalInfo {
                        name,
                        kind,
                        width_bits: None,
                        width_label: Some("[?]".to_owned()),
                        signed: false,
                    });
                }
                // Unpacked arrays, real, string, class, dynamic/queue, interface, etc. are not directly probeable.
                _ => {}
            }
        }

        signals
    }

    fn span_to_location(
        &self,
        ast_file_index: usize,
        span: astli::text::Span,
    ) -> (Option<FileId>, TextRange) {
        let reported = self.origins.reported_at(span);
        if let Some(path) = self.origins.path(reported.src_id)
            && let Some(&file_id) = self.source_by_path.get(&clean(path))
        {
            return (
                Some(file_id),
                TextRange::new(TextSize::from(reported.start), TextSize::from(reported.end)),
            );
        }
        let fallback = self.adapter_file_ids.get(ast_file_index).copied();
        (fallback, TextRange::empty(TextSize::from(0)))
    }
}

pub(crate) fn format_packed_width_label(packed: &Packed) -> Option<String> {
    match &packed.shape {
        Shape::Scalar => None,
        Shape::Vector { .. } => {
            if packed.width <= 1 {
                None
            } else {
                Some(format!("[{}]", packed.width))
            }
        }
        Shape::Array { .. } => {
            let mut out = String::new();
            let mut cur = packed;
            loop {
                match &cur.shape {
                    Shape::Array {
                        left,
                        right,
                        element,
                    } => {
                        let len = left.abs_diff(*right).saturating_add(1);
                        out.push_str(&format!("[{len}]"));
                        cur = element;
                    }
                    Shape::Vector { .. } => {
                        out.push_str(&format!("[{}]", cur.width));
                        break;
                    }
                    Shape::Struct(st) => {
                        if let Some(name) = &st.name {
                            out.push_str(&format!("<{name}>"));
                        } else {
                            out.push_str(&format!("[{}]", cur.width));
                        }
                        break;
                    }
                    Shape::Enum(en) => {
                        if let Some(name) = &en.name {
                            out.push_str(&format!("<{name}>"));
                        } else {
                            out.push_str(&format!("[{}]", cur.width));
                        }
                        break;
                    }
                    Shape::Scalar => break,
                }
            }
            (!out.is_empty()).then_some(out)
        }
        Shape::Struct(st) => Some(match &st.name {
            Some(name) => format!("<{name}>"),
            None => format!("[{}]", packed.width),
        }),
        Shape::Enum(en) => Some(match &en.name {
            Some(name) => format!("<{name}>"),
            None => format!("[{}]", packed.width),
        }),
    }
}

fn is_syntactically_packed_integral(ty: &Type) -> bool {
    // Any unpacked dimensions exclude it from being directly packed.
    if ty.dims.len() > ty.packed {
        return false;
    }
    match &ty.kind {
        TypeKind::Implicit { .. } | TypeKind::Enum(_) => true,
        TypeKind::Builtin { keyword, .. } => matches!(
            keyword,
            SyntaxKind::LOGIC_KW
                | SyntaxKind::REG_KW
                | SyntaxKind::BIT_KW
                | SyntaxKind::BYTE_KW
                | SyntaxKind::SHORTINT_KW
                | SyntaxKind::INT_KW
                | SyntaxKind::LONGINT_KW
                | SyntaxKind::INTEGER_KW
                | SyntaxKind::TIME_KW
        ),
        TypeKind::Struct { packed, .. } => *packed,
        _ => false,
    }
}

/// Fast single-file syntactic signal extractor used as a fallback before full
/// background semantic elaboration completes.
pub fn extract_sv_module_signals(path: &Path, text: &str, module_name: &str) -> Vec<SvSignalInfo> {
    let tree = SyntaxTree::parse(path.to_owned(), text.to_owned());
    let Some(file) = ast::SourceFile::cast(tree.root().clone()) else {
        return Vec::new();
    };
    let mut target: Option<ast::ModuleDecl> = None;
    for item in file.items() {
        if let ast::Item::ModuleDecl(module) = item
            && let Some(name_tok) = module.name()
            && clean_ident(&name_tok) == module_name
        {
            target = Some(module);
            break;
        }
    }
    let Some(module) = target else {
        return Vec::new();
    };

    let mut signals = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();

    // 1. Header ports (ANSI or non-ANSI)
    if let Some(port_list) = module.port_list() {
        for port in port_list.ports() {
            let Some(decl) = port.declarator() else {
                continue;
            };
            // Skip unpacked port arrays
            if decl.dimensions().next().is_some() {
                continue;
            }
            let Some(name_tok) = decl.name() else {
                continue;
            };
            let name = clean_ident(&name_tok);
            if name.is_empty() {
                continue;
            }
            let kind = port_direction_kind(port.syntax()).unwrap_or(SvSignalKind::Wire);
            let raw_ty = port.data_type().map(|d| d.syntax().text().to_string());
            if raw_ty.as_deref().is_some_and(is_non_packed_type_text) {
                continue;
            }
            let (width_bits, width_label) = parse_syntactic_packed_dims(raw_ty.as_deref());
            let signed = raw_ty.as_deref().is_some_and(|s| has_keyword(s, "signed"));
            if !by_name.contains_key(&name) {
                by_name.insert(name.clone(), signals.len());
                signals.push(SvSignalInfo {
                    name,
                    kind,
                    width_bits,
                    width_label,
                    signed,
                });
            }
        }
    }

    // 2. Body PortDecls (non-ANSI) and module-level VarDecls (logic/reg/wire/bit/etc.)
    for item in module.items() {
        match item {
            ast::Item::PortDecl(port_decl) => {
                let kind = match port_decl.direction().map(|t| t.kind()) {
                    Some(SyntaxKind::INPUT_KW) => SvSignalKind::Input,
                    Some(SyntaxKind::OUTPUT_KW) => SvSignalKind::Output,
                    Some(SyntaxKind::INOUT_KW) => SvSignalKind::InOut,
                    _ => SvSignalKind::Wire,
                };
                let raw_ty = port_decl.data_type().map(|d| d.syntax().text().to_string());
                if raw_ty.as_deref().is_some_and(is_non_packed_type_text) {
                    continue;
                }
                let (width_bits, width_label) = parse_syntactic_packed_dims(raw_ty.as_deref());
                let signed = raw_ty.as_deref().is_some_and(|s| has_keyword(s, "signed"));
                for decl in port_decl.declarators() {
                    if decl.dimensions().next().is_some() {
                        continue;
                    }
                    let Some(name_tok) = decl.name() else {
                        continue;
                    };
                    let name = clean_ident(&name_tok);
                    if name.is_empty() {
                        continue;
                    }
                    if let Some(&idx) = by_name.get(&name) {
                        signals[idx].kind = kind;
                        signals[idx].width_bits = width_bits;
                        signals[idx].width_label = width_label.clone();
                        signals[idx].signed = signed;
                    } else {
                        by_name.insert(name.clone(), signals.len());
                        signals.push(SvSignalInfo {
                            name,
                            kind,
                            width_bits,
                            width_label: width_label.clone(),
                            signed,
                        });
                    }
                }
            }
            ast::Item::VarDecl(var_decl) => {
                let raw_ty = var_decl.data_type().map(|d| d.syntax().text().to_string());
                let decl_text = var_decl.syntax().text().to_string();
                let ty_text = raw_ty.as_deref().unwrap_or(decl_text.as_str());
                if is_non_packed_type_text(ty_text) {
                    continue;
                }
                let kind = var_decl_kind(var_decl.syntax());
                let (width_bits, width_label) = parse_syntactic_packed_dims(Some(ty_text));
                let signed = has_keyword(ty_text, "signed");
                for decl in var_decl.declarators() {
                    // Skip unpacked arrays (`logic [7:0] mem [0:255]`)
                    if decl.dimensions().next().is_some() {
                        continue;
                    }
                    let Some(name_tok) = decl.name() else {
                        continue;
                    };
                    let name = clean_ident(&name_tok);
                    if name.is_empty() || by_name.contains_key(&name) {
                        continue;
                    }
                    by_name.insert(name.clone(), signals.len());
                    signals.push(SvSignalInfo {
                        name,
                        kind,
                        width_bits,
                        width_label: width_label.clone(),
                        signed,
                    });
                }
            }
            _ => {}
        }
    }

    signals
}

fn clean_ident(token: &SyntaxToken) -> String {
    let text = token.text().trim();
    text.strip_prefix('\\').unwrap_or(text).to_owned()
}

fn port_direction_kind(node: &astli::syntax::SyntaxNode) -> Option<SvSignalKind> {
    for tok in node.children_with_tokens().filter_map(|e| e.into_token()) {
        match tok.kind() {
            SyntaxKind::INPUT_KW => return Some(SvSignalKind::Input),
            SyntaxKind::OUTPUT_KW => return Some(SvSignalKind::Output),
            SyntaxKind::INOUT_KW => return Some(SvSignalKind::InOut),
            _ => {}
        }
    }
    None
}

fn var_decl_kind(node: &astli::syntax::SyntaxNode) -> SvSignalKind {
    for tok in node
        .descendants_with_tokens()
        .filter_map(|e| e.into_token())
    {
        match tok.kind() {
            SyntaxKind::WIRE_KW
            | SyntaxKind::TRI_KW
            | SyntaxKind::SUPPLY0_KW
            | SyntaxKind::SUPPLY1_KW => return SvSignalKind::Wire,
            SyntaxKind::REG_KW => return SvSignalKind::Reg,
            SyntaxKind::LOGIC_KW | SyntaxKind::BIT_KW => return SvSignalKind::Logic,
            _ => {}
        }
    }
    SvSignalKind::Logic
}

fn has_keyword(text: &str, keyword: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|tok| tok == keyword)
}

pub(crate) fn is_non_packed_type_text(text: &str) -> bool {
    has_keyword(text, "real")
        || has_keyword(text, "shortreal")
        || has_keyword(text, "realtime")
        || has_keyword(text, "string")
        || has_keyword(text, "event")
        || has_keyword(text, "chandle")
        || has_keyword(text, "genvar")
        || (has_keyword(text, "struct") && !has_keyword(text, "packed"))
}

fn parse_syntactic_packed_dims(raw_ty: Option<&str>) -> (Option<u32>, Option<String>) {
    let Some(ty) = raw_ty else {
        return (Some(1), None);
    };
    let mut dims = Vec::new();
    let mut rest = ty;
    let mut has_symbolic = false;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else {
            break;
        };
        let inner = after[..close].trim();
        if let Some((msb_s, lsb_s)) = inner.split_once(':') {
            if let (Ok(msb), Ok(lsb)) = (
                msb_s.trim().replace('_', "").parse::<i64>(),
                lsb_s.trim().replace('_', "").parse::<i64>(),
            ) {
                let w = msb.abs_diff(lsb).saturating_add(1) as u32;
                dims.push(w);
            } else {
                has_symbolic = true;
            }
        } else if let Ok(w) = inner.replace('_', "").parse::<u32>() {
            dims.push(w);
        } else {
            has_symbolic = true;
        }
        rest = &after[close + 1..];
    }

    if has_symbolic {
        return (None, Some("[?]".to_owned()));
    }
    if dims.is_empty() {
        if has_keyword(ty, "byte") {
            return (Some(8), Some("[8]".to_owned()));
        }
        if has_keyword(ty, "shortint") {
            return (Some(16), Some("[16]".to_owned()));
        }
        if has_keyword(ty, "int") || has_keyword(ty, "integer") {
            return (Some(32), Some("[32]".to_owned()));
        }
        if has_keyword(ty, "longint") || has_keyword(ty, "time") {
            return (Some(64), Some("[64]".to_owned()));
        }
        let trimmed = ty.trim();
        if trimmed.is_empty()
            || has_keyword(ty, "logic")
            || has_keyword(ty, "reg")
            || has_keyword(ty, "wire")
            || has_keyword(ty, "bit")
            || has_keyword(ty, "tri")
            || has_keyword(ty, "supply0")
            || has_keyword(ty, "supply1")
        {
            return (Some(1), None);
        }
        // User-defined typedef / enum / packed struct without explicit bit dims:
        // width cannot be determined syntactically; do not assume 1-bit scalar.
        return (None, Some("[?]".to_owned()));
    }
    let total = dims.iter().copied().fold(1u32, u32::saturating_mul);
    let label = dims.iter().map(|d| format!("[{d}]")).collect::<String>();
    (Some(total), Some(label))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elaborates_sv_signals_with_parameters_packed_structs_and_excludes_unpacked_arrays() {
        let src = SvSource {
            file: FileId(1),
            path: PathBuf::from("dut.sv"),
            text: r#"
typedef struct packed {
    logic [3:0] hdr;
    logic [7:0] payload;
} pkt_t;

typedef enum logic [1:0] { IDLE, RUN, DONE } state_t;

module dut #(parameter int W = 8) (
    input logic clk,
    input logic signed [W-1:0] din,
    output logic [W-1:0] dout
);
    localparam int DEPTH = 16;
    logic [W-1:0] acc;
    wire [3:0] nibble;
    reg flag;
    pkt_t cur_pkt;
    state_t fsm_state;
    logic [7:0] mem [0:DEPTH-1];
    real unused_real;

    always_ff @(posedge clk) begin
        int loop_i;
        acc <= din;
        flag <= din[0];
    end
    assign nibble = acc[3:0];
    assign dout = acc;
endmodule
"#
            .to_owned(),
        };

        let session = SvElaborationSession::new(&[src], &[], &[]).expect("session");
        let elab = session
            .elaborate_module("dut", &[("W".into(), "12".into())])
            .expect("elaborated dut");

        let by_name: HashMap<&str, &SvSignalInfo> =
            elab.signals.iter().map(|s| (s.name.as_str(), s)).collect();

        assert_eq!(by_name["clk"].width_bits, Some(1));
        assert_eq!(by_name["clk"].kind, SvSignalKind::Input);

        assert_eq!(by_name["din"].width_bits, Some(12));
        assert!(by_name["din"].signed);

        assert_eq!(by_name["acc"].width_bits, Some(12));
        assert_eq!(by_name["acc"].kind, SvSignalKind::Logic);

        assert_eq!(by_name["nibble"].width_bits, Some(4));
        assert_eq!(by_name["nibble"].kind, SvSignalKind::Wire);

        assert_eq!(by_name["flag"].width_bits, Some(1));
        assert_eq!(by_name["flag"].kind, SvSignalKind::Reg);

        assert_eq!(by_name["cur_pkt"].width_bits, Some(12));
        assert_eq!(by_name["cur_pkt"].width_label.as_deref(), Some("<pkt_t>"));

        assert_eq!(by_name["fsm_state"].width_bits, Some(2));
        assert_eq!(
            by_name["fsm_state"].width_label.as_deref(),
            Some("<state_t>")
        );

        // Excluded: localparam, unpacked array, real, procedural local variable
        assert!(!by_name.contains_key("DEPTH"));
        assert!(!by_name.contains_key("mem"));
        assert!(!by_name.contains_key("unused_real"));
        assert!(!by_name.contains_key("loop_i"));
    }

    #[test]
    fn preserves_generate_blocks_and_lucid_stub_params() {
        let src = SvSource {
            file: FileId(1),
            path: PathBuf::from("top.sv"),
            text: r#"
module top #(parameter int USE_FAST = 1) (input logic clk);
    generate
        if (USE_FAST) begin : g_fast
            lucid_leaf #(.SIZE(16)) u_leaf (.clk(clk));
        end else begin : g_slow
            lucid_leaf #(.SIZE(4)) u_leaf (.clk(clk));
        end
    endgenerate
endmodule
"#
            .to_owned(),
        };
        let stubs = vec![LucidStubSpec {
            name: "lucid_leaf".into(),
            params: vec![("SIZE".into(), "8".into())],
        }];
        let session = SvElaborationSession::new(&[src], &[], &stubs).expect("session");
        let elab = session.elaborate_module("top", &[]).expect("top");

        assert_eq!(elab.children.len(), 1);
        match &elab.children[0] {
            SvElaboratedChild::GenerateBlock { label, children } => {
                assert_eq!(label, "g_fast");
                assert_eq!(children.len(), 1);
                match &children[0] {
                    SvElaboratedChild::Instance {
                        instance_name,
                        module_name,
                        is_lucid_stub,
                        lucid_params,
                        ..
                    } => {
                        assert_eq!(instance_name, "u_leaf");
                        assert_eq!(module_name, "lucid_leaf");
                        assert!(*is_lucid_stub);
                        assert_eq!(lucid_params.len(), 1);
                        assert_eq!(lucid_params[0].0, "SIZE");
                    }
                    other => panic!("expected instance, got {other:?}"),
                }
            }
            other => panic!("expected generate block, got {other:?}"),
        }
    }
}
