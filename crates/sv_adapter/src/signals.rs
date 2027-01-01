use std::{
    collections::{HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use alchitry_diagnostics::FileId;
use astli::{
    parse::{SyntaxTree, parse_expanded},
    preproc::{Build, Session},
    sema::{
        BodyId, ChildEntry, Design, Elaboration, EntryKind, Hierarchy, Member, Packed,
        ParameterValue, ScopeKind, Shape, SymbolKind, SymbolRef, TopSetting, Ty, Type, TypeKind,
        Value,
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
    stub_by_sv: HashMap<String, LucidStubSpec>,
    default_module_cache: Mutex<HashMap<String, Option<Arc<SvElaboratedModule>>>>,
}

impl SvElaborationSession {
    /// Builds a reusable elaboration session over non-test SV sources, headers, and Lucid stubs.
    /// Returns `None` if there are no SV sources or if `astli` panics.
    pub fn new(
        sources: &[SvSource],
        headers: &[SvSource],
        lucid_stubs: &[LucidStubSpec],
    ) -> Option<Self> {
        Self::new_with_config(sources, headers, lucid_stubs, &[], &[], &[])
    }

    /// Builds an elaboration session with additional preprocessor defines, include directories,
    /// and extra SV sources (such as synthetic `lucid_globals.sv`).
    pub fn new_with_config(
        sources: &[SvSource],
        headers: &[SvSource],
        lucid_stubs: &[LucidStubSpec],
        defines: &[(String, String)],
        include_dirs: &[PathBuf],
        extra_sources: &[SvSource],
    ) -> Option<Self> {
        if sources.is_empty() {
            return None;
        }
        catch_unwind(AssertUnwindSafe(|| {
            Self::new_inner(
                sources,
                headers,
                lucid_stubs,
                defines,
                include_dirs,
                extra_sources,
            )
        }))
        .ok()
    }

    fn new_inner(
        sources: &[SvSource],
        headers: &[SvSource],
        lucid_stubs: &[LucidStubSpec],
        defines: &[(String, String)],
        extra_include_dirs: &[PathBuf],
        extra_sources: &[SvSource],
    ) -> Self {
        let mut all_sources = extra_sources.to_vec();
        all_sources.extend_from_slice(sources);
        let stub_by_sv: HashMap<String, LucidStubSpec> = lucid_stubs
            .iter()
            .map(|s| (s.sv_name.clone(), s.clone()))
            .collect();
        let stub_file_index = if lucid_stubs.is_empty() {
            None
        } else {
            let mut stub_text = String::new();
            for stub in lucid_stubs {
                stub_text.push_str("module ");
                stub_text.push_str(&stub.sv_name);
                if !stub.params.is_empty() {
                    stub_text.push_str(" #(\n");
                    for (idx, param) in stub.params.iter().enumerate() {
                        let comma = if idx + 1 < stub.params.len() { "," } else { "" };
                        stub_text.push_str(&format!(
                            "    parameter {} = {}{comma}\n",
                            param.sv_name, param.default_expr
                        ));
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
        for dir in extra_include_dirs {
            let cleaned = clean(dir);
            if !include_dirs.contains(&cleaned) {
                include_dirs.push(cleaned);
            }
        }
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
        for (name, value) in defines {
            if !name.trim().is_empty() {
                build = build.define(name.clone(), value.clone());
            }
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
            stub_by_sv,
            default_module_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Elaborates `module_name` with optional concrete SV literal parameter overrides and returns
    /// its resolved `SvModule` interface (including concrete port widths, bounds, and packed structs).
    pub fn elaborate_module_interface(
        &self,
        module_name: &str,
        param_overrides: &[(String, String)],
    ) -> Option<crate::SvModule> {
        catch_unwind(AssertUnwindSafe(|| {
            self.elaborate_module_interface_inner(module_name, param_overrides)
        }))
        .ok()
        .flatten()
    }

    fn elaborate_module_interface_inner(
        &self,
        module_name: &str,
        param_overrides: &[(String, String)],
    ) -> Option<crate::SvModule> {
        if self.stub_by_sv.contains_key(module_name) {
            return None;
        }
        let def_ref = self.design.definition(module_name)?;
        if Some(def_ref.file.index()) == self.stub_file_index {
            return None;
        }
        let root_body = if param_overrides.is_empty() {
            self.elaboration.body(def_ref)?
        } else {
            let settings: Vec<(String, TopSetting)> = param_overrides
                .iter()
                .map(|(k, v)| (k.clone(), TopSetting::Literal(v.clone())))
                .collect();
            self.elaboration.top_with(module_name, &settings).ok()?
        };
        let hierarchy = Hierarchy::new(&self.elaboration, &[root_body]);
        let &root_idx = hierarchy.tops.first()?;
        let body_entry = hierarchy.bodies.get(root_idx)?;
        let definition = body_entry.definition.as_ref()?;
        if definition.keyword != "module" {
            return None;
        }
        let (ast_file, name_span) = definition.at;
        let source_file = *self.adapter_file_ids.get(ast_file.index())?;
        let (name_file, name_range) =
            crate::source_location(name_span, &self.origins, &self.source_by_path, source_file);
        let name_range = if name_file == source_file {
            name_range
        } else {
            TextRange::empty(TextSize::from(0))
        };
        let hir = &self.design[ast_file];
        let mut param_has_default = HashMap::new();
        let mut port_hir_symbols = HashMap::new();
        if let SymbolKind::Definition {
            scope,
            parameters,
            ports,
            ..
        } = &self.design.symbol(def_ref).kind
        {
            let body_decls = hir[*scope].members.iter().filter_map(|member| {
                let Member::Declare(sym_id) = member else {
                    return None;
                };
                Some(*sym_id)
            });
            for sym_id in parameters.iter().copied().chain(body_decls) {
                if let SymbolKind::Parameter(param) = &hir[sym_id].kind {
                    param_has_default
                        .entry(hir[sym_id].name.text.as_ref())
                        .or_insert(param.value.is_some());
                }
            }
            for &port_id in ports {
                port_hir_symbols.insert(hir[port_id].name.text.as_ref(), port_id);
            }
        }
        let params = definition
            .parameters
            .iter()
            .map(|parameter| {
                let is_type = matches!(parameter.value, ParameterValue::Type(_));
                let default = match &parameter.value {
                    ParameterValue::Value { value, .. } => sv_bits(value),
                    ParameterValue::Type(_) => None,
                };
                let has_default = param_has_default
                    .get(parameter.name.as_ref())
                    .copied()
                    .unwrap_or(match &parameter.value {
                        ParameterValue::Value { value, .. } => {
                            parameter.default && !matches!(value, astli::sema::Value::Unknown)
                        }
                        ParameterValue::Type(ty) => !matches!(ty, Ty::Unknown),
                    });
                crate::SvParam {
                    name: parameter.name.as_ref().to_owned(),
                    local: parameter.local,
                    is_type,
                    has_default,
                    default,
                }
            })
            .collect();
        let mut ports = Vec::new();
        let mut interface_ports = Vec::new();
        for port in &definition.ports {
            match port {
                astli::sema::PortEntry::Interface {
                    name,
                    ty: (_, span),
                } => {
                    let (interface_name, modport) = port_hir_symbols
                        .get(name.as_ref())
                        .and_then(|&port_id| {
                            let SymbolKind::Port(hir_port) = &hir[port_id].kind else {
                                return None;
                            };
                            crate::extract_interface_port_type(hir, &hir_port.ty, &self.origins)
                        })
                        .unwrap_or_else(|| {
                            crate::parse_interface_port_type(self.origins.slice(*span))
                        });
                    interface_ports.push(crate::SvInterfacePort {
                        name: name.as_ref().to_owned(),
                        interface_name,
                        modport,
                    });
                }
                astli::sema::PortEntry::Data {
                    name,
                    direction,
                    ty,
                } => {
                    let (packed_ranges, unpacked_ranges) = crate::elaborated_ty_ranges(ty);
                    ports.push(crate::SvPort {
                        name: name.as_ref().to_owned(),
                        direction: crate::sv_direction(*direction),
                        signed: crate::ty_is_signed(ty),
                        ty: crate::sv_type(ty),
                        dims: Vec::new(),
                        packed_ranges,
                        unpacked_ranges,
                        param_dependent: false,
                        dims_depend_on_local: false,
                    });
                }
            }
        }
        Some(crate::SvModule {
            name: definition.name.as_ref().to_owned(),
            file: source_file,
            name_range,
            params,
            ports,
            interface_ports,
        })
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

    /// Elaborates `module_name` with default parameters and caches the result for the
    /// lifetime of this session so repeated hover queries in the same module avoid re-elaboration.
    pub fn elaborate_module_cached(&self, module_name: &str) -> Option<Arc<SvElaboratedModule>> {
        if let Ok(cache) = self.default_module_cache.lock()
            && let Some(cached) = cache.get(module_name)
        {
            return cached.clone();
        }
        let elaborated = self.elaborate_module(module_name, &[]).map(Arc::new);
        if let Ok(mut cache) = self.default_module_cache.lock() {
            cache.insert(module_name.to_owned(), elaborated.clone());
        }
        elaborated
    }

    fn elaborate_module_inner(
        &self,
        module_name: &str,
        param_overrides: &[(String, String)],
    ) -> Option<SvElaboratedModule> {
        if self.stub_by_sv.contains_key(module_name) {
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

    /// Returns elaborated packed/unpacked bit shapes and outer-to-inner dimensions for
    /// signals declared in `module_name`, used to enrich SV timing source maps.
    pub fn signal_shapes_for_module(
        &self,
        module_name: &str,
    ) -> HashMap<String, (Vec<u32>, crate::SvTimingShape)> {
        self.signal_shapes_and_signed_for_module(module_name)
            .into_iter()
            .map(|(name, (dims, shape, _signed))| (name, (dims, shape)))
            .collect()
    }

    /// Returns elaborated `(dims, shape, signed)` for signals declared in `module_name`.
    pub fn signal_shapes_and_signed_for_module(
        &self,
        module_name: &str,
    ) -> HashMap<String, (Vec<u32>, crate::SvTimingShape, bool)> {
        catch_unwind(AssertUnwindSafe(|| {
            self.signal_shapes_and_signed_for_module_inner(module_name)
        }))
        .unwrap_or_default()
    }

    fn signal_shapes_and_signed_for_module_inner(
        &self,
        module_name: &str,
    ) -> HashMap<String, (Vec<u32>, crate::SvTimingShape, bool)> {
        let mut out = HashMap::new();
        if self.stub_by_sv.contains_key(module_name) {
            return out;
        }
        let Some(def_ref) = self.design.definition(module_name) else {
            return out;
        };
        if Some(def_ref.file.index()) == self.stub_file_index {
            return out;
        }
        let Some(body) = self.elaboration.body(def_ref) else {
            return out;
        };
        let (file, scope) = self.elaboration.scope(body);
        if Some(file.index()) == self.stub_file_index {
            return out;
        }
        let hir = &self.design[file];
        if hir[scope].kind != ScopeKind::Definition {
            return out;
        }
        for member in &hir[scope].members {
            let &Member::Declare(symbol_id) = member else {
                continue;
            };
            let sym = &hir[symbol_id];
            let name = sym.name.text.to_string();
            if name.is_empty() || out.contains_key(&name) {
                continue;
            }
            if !matches!(
                sym.kind,
                SymbolKind::Port(_) | SymbolKind::Net(_) | SymbolKind::Variable(_)
            ) {
                continue;
            }
            let ty = self.elaboration.type_of(body, symbol_id);
            let signed = matches!(&ty, Ty::Packed(packed) if packed.signed);
            if let Some(shape) = ty_to_timing_shape(&ty) {
                let dims = shape_dims(&shape);
                out.insert(name, (dims, shape, signed));
            }
        }
        out
    }

    /// Extracts CTFE-elaborated enum tables, signed signals, and scalar `parameter`/`localparam`
    /// values for `module_name` (including package-qualified enums and package constants).
    pub(crate) fn waveform_module_metadata(
        &self,
        module_name: &str,
    ) -> Option<SvElaboratedWaveformMeta> {
        catch_unwind(AssertUnwindSafe(|| {
            self.waveform_module_metadata_inner(module_name)
        }))
        .ok()
        .flatten()
    }

    fn waveform_module_metadata_inner(
        &self,
        module_name: &str,
    ) -> Option<SvElaboratedWaveformMeta> {
        if self.stub_by_sv.contains_key(module_name) {
            return None;
        }
        let def_ref = self.design.definition(module_name)?;
        if Some(def_ref.file.index()) == self.stub_file_index {
            return None;
        }
        let body = self.elaboration.body(def_ref)?;
        let (file, scope) = self.elaboration.scope(body);
        if Some(file.index()) == self.stub_file_index {
            return None;
        }
        let hir = &self.design[file];
        if hir[scope].kind != ScopeKind::Definition {
            return None;
        }

        let mut meta = SvElaboratedWaveformMeta::default();

        // 1. Collect module-level signals, enum types, signedness, and scalar params/localparams.
        for member in &hir[scope].members {
            let &Member::Declare(symbol_id) = member else {
                continue;
            };
            let sym = &hir[symbol_id];
            let name = sym.name.text.to_string();
            if name.is_empty() {
                continue;
            }
            match sym.kind {
                SymbolKind::Port(_) | SymbolKind::Net(_) | SymbolKind::Variable(_) => {
                    let ty = self.elaboration.type_of(body, symbol_id);
                    if let Ty::Packed(packed) = &ty {
                        if packed.signed {
                            meta.signed_signals.insert(name.clone());
                        }
                        if let Shape::Enum(enum_ty) = &packed.shape
                            && let Some(table) = self.extract_enum_table(enum_ty)
                        {
                            meta.enum_signals.insert(name, table);
                        }
                    }
                }
                SymbolKind::Parameter(_) => {
                    let val = self.elaboration.value(body, symbol_id);
                    if let Some(v) = value_to_u64(&val) {
                        meta.param_values.insert(name, v);
                    }
                }
                _ => {}
            }
        }

        // 2. Collect package-level scalar parameters/localparams for `pkg::CONST` and imports.
        for (pkg_file, pkg_hir) in self.design.files() {
            if Some(pkg_file.index()) == self.stub_file_index {
                continue;
            }
            for member in &pkg_hir[pkg_hir.root()].members {
                let &Member::Declare(sym_id) = member else {
                    continue;
                };
                let sym = &pkg_hir[sym_id];
                let SymbolKind::Definition {
                    keyword: SyntaxKind::PACKAGE_KW,
                    scope: pkg_scope,
                    ..
                } = sym.kind
                else {
                    continue;
                };
                let pkg_name = sym.name.text.to_string();
                let pkg_ref = SymbolRef {
                    file: pkg_file,
                    symbol: sym_id,
                };
                let Some(pkg_body) = self.elaboration.body(pkg_ref) else {
                    continue;
                };
                for pkg_member in &pkg_hir[pkg_scope].members {
                    let &Member::Declare(param_id) = pkg_member else {
                        continue;
                    };
                    if matches!(pkg_hir[param_id].kind, SymbolKind::Parameter(_)) {
                        let pname = pkg_hir[param_id].name.text.to_string();
                        let val = self.elaboration.value(pkg_body, param_id);
                        if let Some(v) = value_to_u64(&val) {
                            meta.package_param_values
                                .insert((pkg_name.clone(), pname), v);
                        }
                    }
                }
            }
        }

        Some(meta)
    }

    fn extract_enum_table(&self, enum_ty: &astli::sema::EnumTy) -> Option<crate::SvWaveformEnum> {
        let mut states = Vec::new();
        for &member_ref in &enum_ty.members {
            let member_hir = &self.design[member_ref.file];
            let member_sym = &member_hir[member_ref.symbol];
            let member_name = member_sym.name.text.to_string();
            let owner_scope = member_hir.enclosing(member_sym.scope, ScopeKind::Definition)?;
            let owner_sym = member_hir[owner_scope].owner?;
            let owner_ref = SymbolRef {
                file: member_ref.file,
                symbol: owner_sym,
            };
            let owner_body = self.elaboration.body(owner_ref)?;
            let val = self.elaboration.value(owner_body, member_ref.symbol);
            let num = value_to_u64(&val)?;
            states.push((num, member_name));
        }
        if states.is_empty() {
            return None;
        }
        let mut table_name = enum_ty.name.as_deref().unwrap_or("enum").to_owned();
        if let Some(td_ref) = enum_ty.typedef {
            let td_hir = &self.design[td_ref.file];
            if let Some(scope) =
                td_hir.enclosing(td_hir[td_ref.symbol].scope, ScopeKind::Definition)
                && let Some(owner_sym) = td_hir[scope].owner
                && matches!(
                    td_hir[owner_sym].kind,
                    SymbolKind::Definition {
                        keyword: SyntaxKind::PACKAGE_KW,
                        ..
                    }
                )
            {
                let pkg = td_hir[owner_sym].name.text.as_ref();
                if !pkg.is_empty() && !table_name.contains("::") {
                    table_name = format!("{pkg}::{table_name}");
                }
            }
        }
        Some(crate::SvWaveformEnum {
            name: table_name,
            states,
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
                    let stub_spec = self.stub_by_sv.get(definition.as_ref());
                    let is_lucid_stub = stub_spec.is_some();
                    let resolved_module_name = stub_spec
                        .map(|stub| stub.name.clone())
                        .unwrap_or_else(|| definition.to_string());
                    let (definition_file, definition_range, signals, children, lucid_params) =
                        if let Some(body_idx) = body
                            && let Some(body_entry) = hierarchy.bodies.get(*body_idx)
                        {
                            if let Some(stub) = stub_spec {
                                let mut params = Vec::new();
                                if let Some(def) = &body_entry.definition {
                                    for param in &def.parameters {
                                        if param.local || param.default {
                                            continue;
                                        }
                                        if let ParameterValue::Value { value, .. } = &param.value
                                            && let Some(bits) = sv_bits(value)
                                        {
                                            let lucid_param_name = stub
                                                .params
                                                .iter()
                                                .find(|p| p.sv_name == param.name.as_ref())
                                                .map(|p| p.lucid_name.clone())
                                                .unwrap_or_else(|| param.name.to_string());
                                            params.push((lucid_param_name, bits));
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
                        module_name: resolved_module_name,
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
                    let stub_spec = self.stub_by_sv.get(definition.as_ref());
                    out.push(SvElaboratedChild::Instance {
                        instance_name: entry.name.to_string(),
                        module_name: stub_spec
                            .map(|stub| stub.name.clone())
                            .unwrap_or_else(|| definition.to_string()),
                        dims: None,
                        instantiation_file,
                        instantiation_range,
                        definition_file: None,
                        definition_range: TextRange::empty(0.into()),
                        signals: Vec::new(),
                        children: Vec::new(),
                        lucid_params: Vec::new(),
                        is_lucid_stub: stub_spec.is_some(),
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
                        name: name.clone(),
                        kind,
                        width_bits,
                        width_label,
                        signed: packed.signed,
                    });
                    if let Shape::Struct(st) = &packed.shape
                        && !st.union
                        && width_bits.is_some()
                    {
                        let mut emitted = 0usize;
                        expand_packed_struct_fields(
                            &name,
                            st,
                            kind,
                            &mut signals,
                            &mut seen,
                            0,
                            &mut emitted,
                        );
                    }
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

#[derive(Clone, Debug, Default)]
pub(crate) struct SvElaboratedWaveformMeta {
    pub(crate) signed_signals: HashSet<String>,
    pub(crate) enum_signals: HashMap<String, crate::SvWaveformEnum>,
    pub(crate) param_values: HashMap<String, u64>,
    pub(crate) package_param_values: HashMap<(String, String), u64>,
}

fn value_to_u64(value: &Value) -> Option<u64> {
    let bits = sv_bits(value)?;
    if bits.bits.is_empty() || bits.bits.len() > 64 {
        return None;
    }
    let mut out = 0u64;
    for (idx, &bit) in bits.bits.iter().enumerate() {
        if bit {
            out |= 1u64 << idx;
        }
    }
    Some(out)
}

const MAX_STRUCT_FIELD_EXPAND_DEPTH: usize = 4;
const MAX_STRUCT_FIELDS_PER_SIGNAL: usize = 64;

fn expand_packed_struct_fields(
    prefix: &str,
    st: &astli::sema::StructTy,
    kind: SvSignalKind,
    signals: &mut Vec<SvSignalInfo>,
    seen: &mut HashSet<String>,
    depth: usize,
    emitted: &mut usize,
) {
    if depth >= MAX_STRUCT_FIELD_EXPAND_DEPTH || *emitted >= MAX_STRUCT_FIELDS_PER_SIGNAL {
        return;
    }
    for member in &st.members {
        if *emitted >= MAX_STRUCT_FIELDS_PER_SIGNAL {
            break;
        }
        let member_name = member.name.as_ref();
        if member_name.is_empty() {
            continue;
        }
        let Ty::Packed(packed) = &member.ty else {
            continue;
        };
        if packed.width == 0 {
            continue;
        }
        let full_name = format!("{prefix}.{member_name}");
        if seen.insert(full_name.clone()) {
            *emitted += 1;
            signals.push(SvSignalInfo {
                name: full_name.clone(),
                kind,
                width_bits: Some(packed.width),
                width_label: format_packed_width_label(packed),
                signed: packed.signed,
            });
        }
        if let Shape::Struct(nested) = &packed.shape
            && !nested.union
        {
            expand_packed_struct_fields(
                &full_name,
                nested,
                kind,
                signals,
                seen,
                depth + 1,
                emitted,
            );
        }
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

fn ty_to_timing_shape(ty: &Ty) -> Option<crate::SvTimingShape> {
    match ty {
        Ty::Packed(packed) => packed_to_timing_shape(packed),
        Ty::Array(arr) => {
            let len = arr.left.abs_diff(arr.right).checked_add(1)?;
            let len_u32 = u32::try_from(len).ok()?;
            if len_u32 == 0 {
                return None;
            }
            let elem = ty_to_timing_shape(&arr.element)?;
            Some(crate::SvTimingShape::Array {
                len: len_u32,
                elem: Box::new(elem),
            })
        }
        Ty::Struct(st) if !st.union => {
            let mut fields = Vec::with_capacity(st.members.len());
            for member in &st.members {
                let shape = ty_to_timing_shape(&member.ty)?;
                fields.push(crate::SvTimingStructField {
                    name: member.name.to_string(),
                    shape,
                });
            }
            (!fields.is_empty()).then_some(crate::SvTimingShape::Struct { fields })
        }
        _ => None,
    }
}

fn packed_to_timing_shape(packed: &Packed) -> Option<crate::SvTimingShape> {
    if packed.width == 0 {
        return None;
    }
    match &packed.shape {
        Shape::Scalar => Some(crate::SvTimingShape::Bits { width: 1 }),
        Shape::Vector { .. } | Shape::Enum(_) => Some(crate::SvTimingShape::Bits {
            width: packed.width,
        }),
        Shape::Array {
            left,
            right,
            element,
        } => {
            let len = left.abs_diff(*right).checked_add(1)?;
            let len_u32 = u32::try_from(len).ok()?;
            if len_u32 == 0 {
                return None;
            }
            let elem = packed_to_timing_shape(element)?;
            Some(crate::SvTimingShape::Array {
                len: len_u32,
                elem: Box::new(elem),
            })
        }
        Shape::Struct(st) => {
            if st.union {
                return Some(crate::SvTimingShape::Bits {
                    width: packed.width,
                });
            }
            let mut fields = Vec::with_capacity(st.members.len());
            for member in &st.members {
                let shape = ty_to_timing_shape(&member.ty)?;
                fields.push(crate::SvTimingStructField {
                    name: member.name.to_string(),
                    shape,
                });
            }
            if fields.is_empty() {
                Some(crate::SvTimingShape::Bits {
                    width: packed.width,
                })
            } else {
                Some(crate::SvTimingShape::Struct { fields })
            }
        }
    }
}

fn shape_dims(shape: &crate::SvTimingShape) -> Vec<u32> {
    match shape {
        crate::SvTimingShape::Bits { width } => vec![(*width).max(1)],
        crate::SvTimingShape::Array { len, elem } => {
            let mut dims = vec![*len];
            dims.extend(shape_dims(elem));
            dims
        }
        crate::SvTimingShape::Struct { fields } => {
            let total = fields
                .iter()
                .filter_map(|f| f.shape.bit_width())
                .fold(0u32, |acc, w| acc.saturating_add(w));
            vec![total.max(1)]
        }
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
    let mut typedefs: HashMap<String, (Option<u32>, Option<String>, bool)> = HashMap::new();
    let mut target: Option<ast::ModuleDecl> = None;
    for item in file.items() {
        match item {
            ast::Item::Typedef(td) => collect_typedef_width(&td, &mut typedefs),
            ast::Item::PackageDecl(pkg) => {
                for pkg_item in pkg.items() {
                    if let ast::Item::Typedef(td) = pkg_item {
                        collect_typedef_width(&td, &mut typedefs);
                    }
                }
            }
            ast::Item::ModuleDecl(module)
                if target.is_none()
                    && module
                        .name()
                        .is_some_and(|name_tok| clean_ident(&name_tok) == module_name) =>
            {
                target = Some(module);
            }
            _ => {}
        }
    }
    let Some(module) = target else {
        return Vec::new();
    };
    for item in module.items() {
        if let ast::Item::Typedef(td) = item {
            collect_typedef_width(&td, &mut typedefs);
        }
    }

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
            let (width_bits, width_label, signed) =
                resolve_syntactic_type(raw_ty.as_deref(), &typedefs);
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
                let (width_bits, width_label, signed) =
                    resolve_syntactic_type(raw_ty.as_deref(), &typedefs);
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
                let (width_bits, width_label, signed) =
                    resolve_syntactic_type(Some(ty_text), &typedefs);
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

fn collect_typedef_width(
    td: &ast::Typedef,
    typedefs: &mut HashMap<String, (Option<u32>, Option<String>, bool)>,
) {
    let Some(name_tok) = td.declarator().and_then(|d| d.name()) else {
        return;
    };
    let name = clean_ident(&name_tok);
    if name.is_empty() {
        return;
    }
    let Some(data_ty) = td.data_type() else {
        return;
    };
    let raw_ty = data_ty.syntax().text().to_string();
    if is_non_packed_type_text(&raw_ty) {
        return;
    }
    let (width_bits, width_label, signed) = resolve_syntactic_type(Some(&raw_ty), typedefs);
    if width_bits.is_some() {
        typedefs.insert(name, (width_bits, width_label, signed));
    }
}

pub(crate) fn type_header_prefix(ty: &str) -> &str {
    let end = ty.find(['{', '[', '(']).unwrap_or(ty.len());
    &ty[..end]
}

pub(crate) fn is_syntactically_signed_type(ty: &str) -> bool {
    let header = type_header_prefix(ty);
    if has_keyword(header, "unsigned") {
        return false;
    }
    has_keyword(header, "signed")
        || has_keyword(header, "byte")
        || has_keyword(header, "shortint")
        || has_keyword(header, "int")
        || has_keyword(header, "integer")
        || has_keyword(header, "longint")
}

fn resolve_syntactic_type(
    raw_ty: Option<&str>,
    typedefs: &HashMap<String, (Option<u32>, Option<String>, bool)>,
) -> (Option<u32>, Option<String>, bool) {
    let Some(ty) = raw_ty else {
        return (Some(1), None, false);
    };
    let (width_bits, width_label) = parse_syntactic_packed_dims(Some(ty));
    let mut signed = is_syntactically_signed_type(ty);
    if width_bits.is_some() {
        return (width_bits, width_label, signed);
    }
    // Check if the base type references a known same-file typedef (`clk_t` or `pkg::clk_t`).
    let header = type_header_prefix(ty).trim();
    let base_ident = header
        .rsplit("::")
        .next()
        .unwrap_or("")
        .split_whitespace()
        .last()
        .unwrap_or("");
    if let Some(&(td_bits, ref td_label, td_signed)) = typedefs.get(base_ident) {
        if !has_keyword(header, "unsigned") && !has_keyword(header, "signed") {
            signed = td_signed;
        }
        return (td_bits, td_label.clone(), signed);
    }
    (width_bits, width_label, signed)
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
            sv_name: "lucid_leaf".into(),
            params: vec![crate::LucidStubParam::same("SIZE", "8")],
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

    #[test]
    fn elaborates_module_interface_with_parameter_overrides_and_packed_structs() {
        let src = SvSource {
            file: FileId(2),
            path: PathBuf::from("dut.sv"),
            text: r#"
typedef struct packed {
    logic [3:0] hi;
    logic [3:0] lo;
} pkt_t;

module dut #(parameter int W = 8, parameter int N = 2) (
    input  logic [W-1:0] din,
    output logic [W-1:0] bank [0:N-1],
    output pkt_t pkt
);
    assign pkt = '0;
endmodule
"#
            .to_owned(),
        };
        let session = SvElaborationSession::new(&[src], &[], &[]).expect("session");
        let elab = session
            .elaborate_module_interface(
                "dut",
                &[("W".into(), "12".into()), ("N".into(), "3".into())],
            )
            .expect("elaborated interface");
        let din = elab.ports.iter().find(|p| p.name == "din").unwrap();
        assert_eq!(
            din.ty,
            crate::SvType::Bits {
                width: 12,
                range: Some(crate::SvRange { left: 11, right: 0 }),
            }
        );
        let bank = elab.ports.iter().find(|p| p.name == "bank").unwrap();
        assert_eq!(
            bank.ty,
            crate::SvType::Array {
                size: 3,
                range: crate::SvRange { left: 0, right: 2 },
                packed: false,
                element: Box::new(crate::SvType::Bits {
                    width: 12,
                    range: Some(crate::SvRange { left: 11, right: 0 }),
                }),
            }
        );
        let pkt = elab.ports.iter().find(|p| p.name == "pkt").unwrap();
        assert_eq!(
            pkt.ty,
            crate::SvType::Struct {
                name: Some("pkt_t".into()),
                width: 8,
                members: vec![
                    (
                        "hi".into(),
                        crate::SvType::Bits {
                            width: 4,
                            range: Some(crate::SvRange { left: 3, right: 0 }),
                        }
                    ),
                    (
                        "lo".into(),
                        crate::SvType::Bits {
                            width: 4,
                            range: Some(crate::SvRange { left: 3, right: 0 }),
                        }
                    ),
                ],
            }
        );
    }

    #[test]
    fn expands_nested_packed_struct_fields_and_resolves_typedef_1bit_clock_in_cst_fallback() {
        let src = r#"
typedef logic clk_t;
typedef logic signed [15:0] sample_t;

module dsp (
    input  clk_t    sys_clk,
    input  sample_t din,
    output logic [7:0] dout
);
    typedef struct packed {
        logic [2:0] tag;
        logic       valid;
    } meta_t;
    typedef struct packed {
        meta_t      meta;
        logic [3:0] data;
    } frame_t;

    frame_t cur_frame;
    int     acc;

    assign dout = {cur_frame.meta.tag, cur_frame.meta.valid, cur_frame.data};
endmodule
"#;
        // 1. Elaborated signals expand nested packed struct fields with exact widths.
        let session = SvElaborationSession::new(
            &[SvSource {
                file: FileId(1),
                path: PathBuf::from("dsp.sv"),
                text: src.to_owned(),
            }],
            &[],
            &[],
        )
        .expect("session");
        let root = session.elaborate_module("dsp", &[]).expect("elaborate dsp");
        let names_and_widths: Vec<(&str, Option<u32>, bool)> = root
            .signals
            .iter()
            .map(|s| (s.name.as_str(), s.width_bits, s.signed))
            .collect();
        assert!(
            names_and_widths.contains(&("cur_frame", Some(8), false)),
            "{names_and_widths:?}"
        );
        assert!(
            names_and_widths.contains(&("cur_frame.meta", Some(4), false)),
            "{names_and_widths:?}"
        );
        assert!(
            names_and_widths.contains(&("cur_frame.meta.tag", Some(3), false)),
            "{names_and_widths:?}"
        );
        assert!(
            names_and_widths.contains(&("cur_frame.meta.valid", Some(1), false)),
            "{names_and_widths:?}"
        );
        assert!(
            names_and_widths.contains(&("cur_frame.data", Some(4), false)),
            "{names_and_widths:?}"
        );
        assert!(
            names_and_widths.contains(&("din", Some(16), true)),
            "{names_and_widths:?}"
        );

        // 2. Single-file CST fallback resolves file-local `typedef logic clk_t` and signed `sample_t`/`int`.
        let fallback = extract_sv_module_signals(Path::new("dsp.sv"), src, "dsp");
        let sys_clk = fallback.iter().find(|s| s.name == "sys_clk").unwrap();
        assert_eq!(sys_clk.width_bits, Some(1));
        assert!(!sys_clk.signed);
        let din = fallback.iter().find(|s| s.name == "din").unwrap();
        assert_eq!(din.width_bits, Some(16));
        assert!(din.signed);
        let acc = fallback.iter().find(|s| s.name == "acc").unwrap();
        assert_eq!(acc.width_bits, Some(32));
        assert!(acc.signed);
    }
}
