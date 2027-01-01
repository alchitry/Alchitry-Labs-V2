use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use alchitry_diagnostics::FileId;
use astli::{
    parse::parse_expanded,
    preproc::{Build, Session},
    sema::{
        Arg, BodyId, ChildEntry, Design, Elaboration, EntryKind, Hierarchy, Member, Packed,
        ParameterValue, ScopeKind, Shape, SymbolKind, SymbolRef, TopSetting, Ty, Type, TypeKind,
        Value,
    },
    syntax::{SyntaxElement, SyntaxKind, SyntaxNode},
    text::{Origins, Span, clean},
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
    source_fingerprints: HashMap<FileId, (usize, u64)>,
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
                file: alchitry_diagnostics::synthetic_files::SV_ADAPTER_LUCID_STUBS,
                path: PathBuf::from(alchitry_diagnostics::synthetic_files::SV_LUCID_STUBS_PATH),
                text: stub_text,
            });
            Some(idx)
        };

        let source_by_path: HashMap<PathBuf, FileId> = sources
            .iter()
            .chain(headers)
            .map(|s| (clean(&s.path), s.file))
            .collect();
        let source_fingerprints: HashMap<FileId, (usize, u64)> = sources
            .iter()
            .chain(headers)
            .map(|s| (s.file, (s.text.len(), hash_source_text(&s.text))))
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
            source_fingerprints,
            adapter_file_ids,
            stub_file_index,
            stub_by_sv,
            default_module_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Returns `true` if this session was built from the exact `text` for `file`.
    pub fn matches_source(&self, file: FileId, text: &str) -> bool {
        self.source_fingerprints
            .get(&file)
            .is_some_and(|&(len, hash)| len == text.len() && hash == hash_source_text(text))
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

        let signals = self.extract_body_signals(body_entry.body, used_fallback, false);
        let children = self.collect_children(&hierarchy, &body_entry.children, 0);

        Some(SvElaboratedModule {
            name: module_name.to_owned(),
            definition_file,
            definition_range,
            signals,
            children,
        })
    }

    /// Elaborates `module_name`'s probeable signals for single-file fallback queries,
    /// retaining unresolved named types (e.g. external package typedefs) as `[?]` when
    /// they have no unpacked dimensions and are not interface ports.
    fn elaborate_single_file_signals(&self, module_name: &str) -> Option<Vec<SvSignalInfo>> {
        if self.stub_by_sv.contains_key(module_name) {
            return None;
        }
        let def_ref = self.design.definition(module_name)?;
        if Some(def_ref.file.index()) == self.stub_file_index {
            return None;
        }
        let body = self.elaboration.body(def_ref)?;
        Some(self.extract_body_signals(body, false, true))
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
    /// values for `module_name` (including active generate blocks, `$unit`, and package constants),
    /// preferring a definition in `active_file` when multiple files define identically named modules.
    pub(crate) fn waveform_module_metadata_in_file(
        &self,
        active_file: FileId,
        module_name: &str,
    ) -> Option<SvElaboratedWaveformMeta> {
        catch_unwind(AssertUnwindSafe(|| {
            self.waveform_module_metadata_inner(Some(active_file), module_name)
        }))
        .ok()
        .flatten()
    }

    fn find_definition_in_file(
        &self,
        active_file: Option<FileId>,
        name: &str,
        allow_package: bool,
    ) -> Option<SymbolRef> {
        if let Some(target_file) = active_file {
            for (ast_file, hir) in self.design.files() {
                if Some(ast_file.index()) == self.stub_file_index {
                    continue;
                }
                if self.adapter_file_ids.get(ast_file.index()) != Some(&target_file) {
                    continue;
                }
                for member in &hir[hir.root()].members {
                    let &Member::Declare(sym_id) = member else {
                        continue;
                    };
                    let sym = &hir[sym_id];
                    if sym.name.text.as_ref() != name {
                        continue;
                    }
                    if let SymbolKind::Definition {
                        keyword,
                        prototype: false,
                        ..
                    } = sym.kind
                        && (allow_package || keyword != SyntaxKind::PACKAGE_KW)
                    {
                        return Some(SymbolRef {
                            file: ast_file,
                            symbol: sym_id,
                        });
                    }
                }
            }
        }
        self.design
            .definition(name)
            .or_else(|| allow_package.then(|| self.design.package(name)).flatten())
    }

    fn waveform_module_metadata_inner(
        &self,
        active_file: Option<FileId>,
        module_name: &str,
    ) -> Option<SvElaboratedWaveformMeta> {
        if self.stub_by_sv.contains_key(module_name) {
            return None;
        }
        let def_ref = self.find_definition_in_file(active_file, module_name, false)?;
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

        // 1. Collect module-level and active generate-block signals, enums, signedness, and params.
        let mut gen_prefix = Vec::new();
        self.collect_waveform_body_metadata(body, &mut gen_prefix, &mut meta, 0);

        // 2. Collect `$unit` scalar parameters from the module's own compilation unit and
        //    package-level scalar parameters/localparams from all workspace files.
        for (pkg_file, pkg_hir) in self.design.files() {
            if Some(pkg_file.index()) == self.stub_file_index {
                continue;
            }
            let unit_body =
                (pkg_file == file).then(|| self.elaboration.body_at(pkg_file, pkg_hir.root()));
            for member in &pkg_hir[pkg_hir.root()].members {
                let &Member::Declare(sym_id) = member else {
                    continue;
                };
                let sym = &pkg_hir[sym_id];
                match sym.kind {
                    SymbolKind::Parameter(_) => {
                        if let Some(unit_body) = unit_body {
                            let pname = sym.name.text.to_string();
                            if !pname.is_empty() {
                                let val = self.elaboration.value(unit_body, sym_id);
                                if let Some(v) = value_to_u64(&val) {
                                    meta.unit_param_values.insert(pname, v);
                                }
                            }
                        }
                    }
                    SymbolKind::Definition {
                        keyword: SyntaxKind::PACKAGE_KW,
                        scope: pkg_scope,
                        ..
                    } => {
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
                    _ => {}
                }
            }
        }

        Some(meta)
    }

    fn collect_waveform_body_metadata(
        &self,
        body: BodyId,
        gen_prefix: &mut Vec<String>,
        meta: &mut SvElaboratedWaveformMeta,
        depth: usize,
    ) {
        if depth > 32 {
            return;
        }
        let (file, scope) = self.elaboration.scope(body);
        if Some(file.index()) == self.stub_file_index {
            return;
        }
        let hir = &self.design[file];
        for member in &hir[scope].members {
            let &Member::Declare(symbol_id) = member else {
                continue;
            };
            let sym = &hir[symbol_id];
            let bare = sym.name.text.to_string();
            if bare.is_empty() {
                continue;
            }
            match sym.kind {
                SymbolKind::Port(_) | SymbolKind::Net(_) | SymbolKind::Variable(_) => {
                    let key = if gen_prefix.is_empty() {
                        bare
                    } else {
                        format!("{}.{bare}", gen_prefix.join("."))
                    };
                    let ty = self.elaboration.type_of(body, symbol_id);
                    if let Ty::Packed(packed) = &ty {
                        if packed.signed {
                            meta.signed_signals.insert(key.clone());
                        }
                        if let Shape::Enum(enum_ty) = &packed.shape
                            && let Some(table) = self.extract_enum_table(enum_ty, Some(body))
                        {
                            meta.enum_signals.insert(key, table);
                        }
                    }
                }
                SymbolKind::Parameter(_) if gen_prefix.is_empty() => {
                    let val = self.elaboration.value(body, symbol_id);
                    if let Some(v) = value_to_u64(&val) {
                        meta.param_values.insert(bare, v);
                    }
                }
                _ => {}
            }
        }
        for &block_body in self.elaboration.blocks(body).iter() {
            let (bfile, bscope) = self.elaboration.scope(block_body);
            let label = self.design[bfile][bscope]
                .owner
                .map(|sym| self.design[bfile][sym].name.text.as_ref())
                .filter(|name| !name.is_empty());
            if let Some(label) = label {
                gen_prefix.push(label.to_owned());
                self.collect_waveform_body_metadata(block_body, gen_prefix, meta, depth + 1);
                gen_prefix.pop();
            } else {
                self.collect_waveform_body_metadata(block_body, gen_prefix, meta, depth + 1);
            }
        }
    }

    fn extract_enum_table(
        &self,
        enum_ty: &astli::sema::EnumTy,
        context_body: Option<BodyId>,
    ) -> Option<crate::SvWaveformEnum> {
        let mut states = Vec::new();
        for &member_ref in &enum_ty.members {
            let member_hir = &self.design[member_ref.file];
            let member_sym = &member_hir[member_ref.symbol];
            let member_name = member_sym.name.text.to_string();
            let eval_body = if let Some(ctx_body) = context_body
                && self.elaboration.scope(ctx_body) == (member_ref.file, member_sym.scope)
            {
                ctx_body
            } else {
                self.elaboration.body_at(member_ref.file, member_sym.scope)
            };
            let val = self.elaboration.value(eval_body, member_ref.symbol);
            if let Some(num) = value_to_u64(&val) {
                states.push((num, member_name));
            }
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

    /// Evaluates constant integer parameter overrides on an instantiation `instance_name`
    /// inside `top_module` using `astli`'s IEEE-1800 CTFE engine (preserving exact signedness
    /// and bit widths even when the instantiated DUT definition is not part of this session).
    pub(crate) fn instance_param_overrides(
        &self,
        top_module: &str,
        instance_name: &str,
    ) -> Option<Vec<crate::SvParamOverride>> {
        catch_unwind(AssertUnwindSafe(|| {
            self.instance_param_overrides_inner(top_module, instance_name)
        }))
        .ok()
        .flatten()
    }

    fn instance_param_overrides_inner(
        &self,
        top_module: &str,
        instance_name: &str,
    ) -> Option<Vec<crate::SvParamOverride>> {
        let def_ref = self.design.definition(top_module)?;
        let root_body = self.elaboration.body(def_ref)?;
        let (containing_body, inst_sym) = self.find_instance_symbol(root_body, instance_name, 0)?;
        let (file, _) = self.elaboration.scope(containing_body);
        let SymbolKind::Instance(inst) = &self.design[file][inst_sym].kind else {
            return None;
        };
        let mut overrides = Vec::new();
        let mut positional_slot = 0usize;
        for arg in &inst.parameters {
            match arg {
                Arg::Named { name, value } => {
                    let formal = name.text.to_string();
                    if formal.is_empty() {
                        continue;
                    }
                    if let Some(expr_id) = value {
                        let val = self.elaboration.eval(containing_body, *expr_id);
                        if let Some(num) = value_to_i128(&val) {
                            overrides.push(crate::SvParamOverride::Named(formal, num));
                        }
                    }
                }
                Arg::Implicit { name, value } => {
                    let formal = name.text.to_string();
                    if formal.is_empty() {
                        continue;
                    }
                    let val = self.elaboration.eval(containing_body, *value);
                    if let Some(num) = value_to_i128(&val) {
                        overrides.push(crate::SvParamOverride::Named(formal, num));
                    }
                }
                Arg::Positional(expr_opt) => {
                    let slot = positional_slot;
                    positional_slot += 1;
                    if let Some(expr_id) = expr_opt {
                        let val = self.elaboration.eval(containing_body, *expr_id);
                        if let Some(num) = value_to_i128(&val) {
                            overrides.push(crate::SvParamOverride::Positional(slot, num));
                        }
                    }
                }
                Arg::Wildcard(_) => {}
            }
        }
        Some(overrides)
    }

    fn find_instance_symbol(
        &self,
        body: BodyId,
        instance_name: &str,
        depth: usize,
    ) -> Option<(BodyId, astli::sema::SymbolId)> {
        if depth > 32 {
            return None;
        }
        let (file, scope) = self.elaboration.scope(body);
        let hir = &self.design[file];
        for member in &hir[scope].members {
            if let &Member::Declare(sym_id) = member
                && matches!(hir[sym_id].kind, SymbolKind::Instance(_))
                && hir[sym_id].name.text.as_ref() == instance_name
            {
                return Some((body, sym_id));
            }
        }
        for &block_body in self.elaboration.blocks(body).iter() {
            if let Some(found) = self.find_instance_symbol(block_body, instance_name, depth + 1) {
                return Some(found);
            }
        }
        None
    }

    /// Returns completion entries for all declarations inside package `package_name` from `astli`'s
    /// `Design`/HIR, or `None` if the package is not present in this session.
    pub(crate) fn completion_package_members(
        &self,
        package_name: &str,
    ) -> Option<Vec<SvSemanticMember>> {
        catch_unwind(AssertUnwindSafe(|| {
            self.completion_package_members_inner(package_name)
        }))
        .ok()
        .flatten()
    }

    fn completion_package_members_inner(
        &self,
        package_name: &str,
    ) -> Option<Vec<SvSemanticMember>> {
        let pkg_ref = self.design.package(package_name)?;
        if Some(pkg_ref.file.index()) == self.stub_file_index {
            return None;
        }
        let hir = &self.design[pkg_ref.file];
        let SymbolKind::Definition { scope, .. } = &hir[pkg_ref.symbol].kind else {
            return None;
        };
        let body = self.elaboration.body(pkg_ref)?;
        let mut out = Vec::new();
        for member in &hir[*scope].members {
            let &Member::Declare(sym_id) = member else {
                continue;
            };
            let sym = &hir[sym_id];
            let name = sym.name.text.to_string();
            if name.is_empty() {
                continue;
            }
            match &sym.kind {
                SymbolKind::Typedef(ty_decl) => {
                    let (kind, detail) = match ty_decl.kind {
                        TypeKind::Struct {
                            keyword: SyntaxKind::UNION_KW,
                            ..
                        } => (crate::SvCompletionKind::Struct, "Union typedef".to_owned()),
                        TypeKind::Struct { .. } => {
                            (crate::SvCompletionKind::Struct, "Struct typedef".to_owned())
                        }
                        TypeKind::Enum(_) => {
                            (crate::SvCompletionKind::Enum, "Enum typedef".to_owned())
                        }
                        _ => (crate::SvCompletionKind::Typedef, "Typedef".to_owned()),
                    };
                    out.push(SvSemanticMember {
                        name,
                        kind,
                        detail: Some(detail),
                    });
                }
                SymbolKind::EnumMember { .. } => {
                    let ty = self.elaboration.type_of(body, sym_id);
                    let detail = match &ty {
                        Ty::Packed(Packed {
                            shape: Shape::Enum(en),
                            ..
                        }) => en
                            .name
                            .as_deref()
                            .map(|n| format!("enum {n}"))
                            .unwrap_or_else(|| "Enum variant".to_owned()),
                        _ => "Enum variant".to_owned(),
                    };
                    out.push(SvSemanticMember {
                        name,
                        kind: crate::SvCompletionKind::EnumMember,
                        detail: Some(detail),
                    });
                }
                SymbolKind::Parameter(param) => {
                    let (kind, detail) = if param.is_local() {
                        (crate::SvCompletionKind::Constant, "Localparam".to_owned())
                    } else {
                        (crate::SvCompletionKind::Param, "Parameter".to_owned())
                    };
                    out.push(SvSemanticMember {
                        name,
                        kind,
                        detail: Some(detail),
                    });
                }
                SymbolKind::Variable(_) | SymbolKind::Net(_) => {
                    let ty = self.elaboration.type_of(body, sym_id);
                    out.push(SvSemanticMember {
                        name,
                        kind: crate::SvCompletionKind::Signal,
                        detail: format_ty_detail(&ty),
                    });
                }
                SymbolKind::Subroutine { keyword, .. } => {
                    let detail = if *keyword == SyntaxKind::TASK_KW {
                        "Task".to_owned()
                    } else {
                        "Function".to_owned()
                    };
                    out.push(SvSemanticMember {
                        name,
                        kind: crate::SvCompletionKind::Function,
                        detail: Some(detail),
                    });
                }
                _ => {}
            }
        }
        Some(out)
    }

    /// Returns completion entries for all modports of `interface` `iface_name`.
    pub(crate) fn completion_interface_modports(
        &self,
        iface_name: &str,
    ) -> Option<Vec<SvSemanticMember>> {
        let def_ref = self.design.definition(iface_name)?;
        if Some(def_ref.file.index()) == self.stub_file_index {
            return None;
        }
        let hir = &self.design[def_ref.file];
        let SymbolKind::Definition {
            keyword: SyntaxKind::INTERFACE_KW,
            scope,
            ..
        } = &hir[def_ref.symbol].kind
        else {
            return None;
        };
        let mut out = Vec::new();
        for member in &hir[*scope].members {
            if let &Member::Declare(sym_id) = member
                && matches!(hir[sym_id].kind, SymbolKind::Modport(_))
            {
                let mp = hir[sym_id].name.text.to_string();
                if !mp.is_empty() {
                    out.push(SvSemanticMember {
                        name: mp,
                        kind: crate::SvCompletionKind::Port,
                        detail: Some(format!("modport of {iface_name}")),
                    });
                }
            }
        }
        Some(out)
    }

    /// Returns completion entries for signals/methods/modports of interface `iface_name`,
    /// filtered by `modport` when supplied.
    pub(crate) fn completion_interface_members(
        &self,
        iface_name: &str,
        modport: Option<&str>,
    ) -> Option<Vec<SvSemanticMember>> {
        let def_ref = self.design.definition(iface_name)?;
        if Some(def_ref.file.index()) == self.stub_file_index {
            return None;
        }
        let hir = &self.design[def_ref.file];
        let SymbolKind::Definition {
            keyword: SyntaxKind::INTERFACE_KW,
            scope,
            ..
        } = &hir[def_ref.symbol].kind
        else {
            return None;
        };
        let body = self.elaboration.body(def_ref)?;
        let allowed = modport.and_then(|mp_name| interface_modport_members(hir, *scope, mp_name));

        let mut out = Vec::new();
        for member in &hir[*scope].members {
            let &Member::Declare(sym_id) = member else {
                continue;
            };
            let sym = &hir[sym_id];
            let name = sym.name.text.to_string();
            if name.is_empty() {
                continue;
            }
            if matches!(sym.kind, SymbolKind::Modport(_)) {
                if modport.is_none() {
                    out.push(SvSemanticMember {
                        name,
                        kind: crate::SvCompletionKind::Port,
                        detail: Some("modport".to_owned()),
                    });
                }
                continue;
            }
            if let Some(allowed) = &allowed
                && !allowed.contains(name.as_str())
            {
                continue;
            }
            match &sym.kind {
                SymbolKind::Port(_) => {
                    let ty = self.elaboration.type_of(body, sym_id);
                    out.push(SvSemanticMember {
                        name,
                        kind: crate::SvCompletionKind::Port,
                        detail: format_ty_detail(&ty),
                    });
                }
                SymbolKind::Variable(_) | SymbolKind::Net(_) => {
                    let ty = self.elaboration.type_of(body, sym_id);
                    out.push(SvSemanticMember {
                        name,
                        kind: crate::SvCompletionKind::Signal,
                        detail: format_ty_detail(&ty),
                    });
                }
                SymbolKind::Parameter(param) => {
                    out.push(SvSemanticMember {
                        name,
                        kind: if param.is_local() {
                            crate::SvCompletionKind::Constant
                        } else {
                            crate::SvCompletionKind::Param
                        },
                        detail: Some(if param.is_local() {
                            "Localparam".to_owned()
                        } else {
                            "Parameter".to_owned()
                        }),
                    });
                }
                SymbolKind::Subroutine { .. } => {
                    out.push(SvSemanticMember {
                        name,
                        kind: crate::SvCompletionKind::Function,
                        detail: Some("Interface method".to_owned()),
                    });
                }
                _ => {}
            }
        }
        Some(out)
    }

    /// Resolves a `<expr>.` member chain (`[("pkt", 0), ("hdr", 0)]`) inside `enclosing_unit`
    /// using `astli`'s `Design` and `Elaboration` type solver (handling typedef aliases,
    /// cross-package structs, parameterized widths, array indexing rank checks, and interface
    /// ports/modports). Returns `None` when the root symbol is unknown or a module instance
    /// (allowing the caller to fall back to module/CST lookup).
    pub(crate) fn completion_member_chain(
        &self,
        active_file: FileId,
        enclosing_unit: Option<&str>,
        enclosing_unit_cst: Option<&SyntaxNode>,
        chain: &[(String, usize)],
        cursor: usize,
    ) -> Option<Vec<SvSemanticMember>> {
        catch_unwind(AssertUnwindSafe(|| {
            self.completion_member_chain_inner(
                active_file,
                enclosing_unit,
                enclosing_unit_cst,
                chain,
                cursor,
            )
        }))
        .ok()
        .flatten()
    }

    fn completion_member_chain_inner(
        &self,
        active_file: FileId,
        enclosing_unit: Option<&str>,
        enclosing_unit_cst: Option<&SyntaxNode>,
        chain: &[(String, usize)],
        cursor: usize,
    ) -> Option<Vec<SvSemanticMember>> {
        let ((first, first_indices), rest) = chain.split_first()?;

        // 1. Direct interface type name (`bus_if.` -> modports).
        if rest.is_empty()
            && *first_indices == 0
            && let Some(modports) = self.completion_interface_modports(first)
        {
            return Some(modports);
        }

        let unit_name = enclosing_unit?;
        let def_ref = self.find_definition_in_file(Some(active_file), unit_name, true)?;
        if Some(def_ref.file.index()) == self.stub_file_index {
            return None;
        }
        let body = self.elaboration.body(def_ref)?;
        let (file, root_scope) = self.elaboration.scope(body);
        let hir = &self.design[file];

        // Find the best lexical declaration of `first` in `unit_name` (restricting nested
        // candidates to scopes that genuinely enclose `cursor` in `active_file`).
        let sym_id = self.find_symbol_in_unit_near_cursor(
            file,
            active_file,
            root_scope,
            enclosing_unit_cst,
            first,
            cursor,
        )?;
        let sym_ref = SymbolRef {
            file,
            symbol: sym_id,
        };
        let sym = &hir[sym_id];

        // 2a. Interface port (`bus_if.master bus` or `bus_if bus`).
        if let SymbolKind::Port(port) = &sym.kind
            && let Some(iface_opt) = self.elaboration.interface_port(sym_ref)
        {
            if *first_indices < port.ty.dims.len() {
                return Some(Vec::new());
            }
            let (iface_name, modport) =
                crate::extract_interface_port_type(hir, &port.ty, &self.origins).or_else(|| {
                    let iface_ref = iface_opt?;
                    Some((self.design.symbol(iface_ref).name.text.to_string(), None))
                })?;
            return self.resolve_interface_member_chain(&iface_name, modport.as_deref(), rest);
        }

        // 2b. Interface instance (`bus_if u_bus()`). Module instances return `None` so caller
        //     uses `module_member_completions` (which also covers external Lucid modules).
        if let SymbolKind::Instance(inst) = &sym.kind {
            if *first_indices < inst.dims.len() {
                return Some(Vec::new());
            }
            let target = inst.definition.text.as_ref();
            if let Some(target_ref) = self.design.definition(target)
                && matches!(
                    self.design.symbol(target_ref).kind,
                    SymbolKind::Definition {
                        keyword: SyntaxKind::INTERFACE_KW,
                        ..
                    }
                )
            {
                return self.resolve_interface_member_chain(target, None, rest);
            }
            return None;
        }

        // 2c. Data signal / port / variable / parameter typed as struct/union (or array thereof).
        let sym_body = self.body_for_scope(body, file, sym.scope);
        let ty = self.elaboration.type_of(sym_body, sym_id);
        if matches!(ty, Ty::Unknown) {
            return None;
        }
        resolve_ty_member_chain(ty, *first_indices, rest)
    }

    fn resolve_interface_member_chain(
        &self,
        iface_name: &str,
        modport: Option<&str>,
        rest: &[(String, usize)],
    ) -> Option<Vec<SvSemanticMember>> {
        if rest.is_empty() {
            return self.completion_interface_members(iface_name, modport);
        }
        let def_ref = self.design.definition(iface_name)?;
        let body = self.elaboration.body(def_ref)?;
        let hir = &self.design[def_ref.file];
        let SymbolKind::Definition { scope, .. } = &hir[def_ref.symbol].kind else {
            return None;
        };
        let (sig_name, sig_indices) = &rest[0];
        if let Some(mp_name) = modport
            && let Some(allowed) = interface_modport_members(hir, *scope, mp_name)
            && !allowed.contains(sig_name.as_str())
        {
            return Some(Vec::new());
        }
        let sig_sym = hir[*scope].members.iter().find_map(|member| {
            let &Member::Declare(sym_id) = member else {
                return None;
            };
            (hir[sym_id].name.text.as_ref() == sig_name.as_str()).then_some(sym_id)
        })?;
        let ty = self.elaboration.type_of(body, sig_sym);
        if matches!(ty, Ty::Unknown) {
            return None;
        }
        resolve_ty_member_chain(ty, *sig_indices, &rest[1..])
    }

    fn body_for_scope(
        &self,
        root_body: BodyId,
        file: astli::sema::FileId,
        target_scope: astli::sema::ScopeId,
    ) -> BodyId {
        let (_, root_scope) = self.elaboration.scope(root_body);
        if target_scope == root_scope {
            return root_body;
        }
        let hir = &self.design[file];
        let mut ancestors = HashSet::new();
        let mut cur = Some(target_scope);
        while let Some(scope_id) = cur {
            if scope_id == root_scope {
                break;
            }
            ancestors.insert(scope_id);
            cur = hir[scope_id].parent;
        }
        if ancestors.is_empty() {
            return root_body;
        }
        self.find_deepest_generate_body(root_body, file, &ancestors, 0)
            .unwrap_or(root_body)
    }

    fn find_deepest_generate_body(
        &self,
        body: BodyId,
        file: astli::sema::FileId,
        ancestors: &HashSet<astli::sema::ScopeId>,
        depth: usize,
    ) -> Option<BodyId> {
        if depth > 16 {
            return None;
        }
        for block_body in self.elaboration.blocks(body).iter().copied() {
            let (b_file, b_scope) = self.elaboration.scope(block_body);
            if b_file == file && ancestors.contains(&b_scope) {
                return Some(
                    self.find_deepest_generate_body(block_body, file, ancestors, depth + 1)
                        .unwrap_or(block_body),
                );
            }
            if let Some(found) =
                self.find_deepest_generate_body(block_body, file, ancestors, depth + 1)
            {
                return Some(found);
            }
        }
        None
    }

    fn span_offset_in_file(&self, span: Span, active_file: FileId) -> Option<u32> {
        let mut cur = self.origins.reported_at(span);
        for _ in 0..32 {
            if let Some(path) = self.origins.path(cur.src_id)
                && self.source_by_path.get(&clean(path)) == Some(&active_file)
            {
                return Some(cur.start);
            }
            let parent = self.origins.included_from(cur.src_id)?;
            cur = self.origins.reported_at(parent);
        }
        None
    }

    fn find_symbol_in_unit_near_cursor(
        &self,
        file: astli::sema::FileId,
        active_file: FileId,
        root_scope: astli::sema::ScopeId,
        enclosing_unit_cst: Option<&SyntaxNode>,
        name: &str,
        cursor: usize,
    ) -> Option<astli::sema::SymbolId> {
        let hir = &self.design[file];
        let mut best_local: Option<(usize, u32, astli::sema::SymbolId)> = None;
        let mut root_match: Option<astli::sema::SymbolId> = None;

        for (sym_id, sym) in hir.symbols() {
            if sym.name.text.as_ref() != name {
                continue;
            }
            if !matches!(
                sym.kind,
                SymbolKind::Port(_)
                    | SymbolKind::Variable(_)
                    | SymbolKind::Net(_)
                    | SymbolKind::Instance(_)
                    | SymbolKind::Parameter(_)
            ) {
                continue;
            }
            // Must be within `root_scope` (not inside a different design definition).
            if sym.scope == root_scope {
                root_match = Some(sym_id);
                continue;
            }
            let enclosing_def = hir.enclosing(sym.scope, ScopeKind::Definition);
            if enclosing_def != Some(root_scope) {
                continue;
            }
            let Some(unit_node) = enclosing_unit_cst else {
                continue;
            };
            let Some(decl_offset) = self.span_offset_in_file(sym.name.span, active_file) else {
                continue;
            };
            // Procedural/subroutine locals must be declared at or before `cursor`;
            // generate-block declarations are order-independent within their enclosing arm.
            if hir[sym.scope].kind != ScopeKind::Generate && (decl_offset as usize) > cursor {
                continue;
            }
            let Some(depth) = lexical_scope_depth(unit_node, decl_offset, cursor) else {
                continue;
            };
            if depth == 0 {
                continue;
            }
            if best_local.is_none_or(|(prev_depth, prev_start, _)| {
                (depth, decl_offset) >= (prev_depth, prev_start)
            }) {
                best_local = Some((depth, decl_offset, sym_id));
            }
        }
        best_local.map(|(_, _, id)| id).or(root_match)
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
                                let sigs = self.extract_body_signals(body_entry.body, false, false);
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
        include_unresolved_named: bool,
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
                Ty::Unknown
                    if is_syntactically_packed_integral(decl_ty)
                        || (include_unresolved_named
                            && matches!(decl_ty.kind, TypeKind::Named(_))
                            && decl_ty.dims.len() == decl_ty.packed
                            && self
                                .elaboration
                                .interface_port(SymbolRef {
                                    file,
                                    symbol: symbol_id,
                                })
                                .is_none()) =>
                {
                    signals.push(SvSignalInfo {
                        name,
                        kind,
                        width_bits: None,
                        width_label: Some("[?]".to_owned()),
                        signed: matches!(
                            decl_ty.kind,
                            TypeKind::Implicit {
                                signing: Some(SyntaxKind::SIGNED_KW)
                            } | TypeKind::Builtin {
                                signing: Some(SyntaxKind::SIGNED_KW),
                                ..
                            }
                        ),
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

/// Completion item resolved semantically from `astli`'s `Design` and `Elaboration`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SvSemanticMember {
    pub(crate) name: String,
    pub(crate) kind: crate::SvCompletionKind,
    pub(crate) detail: Option<String>,
}

fn hash_source_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn peel_array_indices(mut ty: Ty, mut indices: usize) -> Option<Ty> {
    while indices > 0 {
        match ty {
            Ty::Array(arr) => {
                ty = arr.element.clone();
                indices -= 1;
            }
            Ty::Dynamic(dyn_ty) => {
                ty = dyn_ty.element.clone();
                indices -= 1;
            }
            Ty::Packed(packed) => match packed.shape {
                Shape::Array { element, .. } => {
                    ty = Ty::Packed((*element).clone());
                    indices -= 1;
                }
                _ => return None,
            },
            _ => return None,
        }
    }
    Some(ty)
}

fn resolve_ty_member_chain(
    root_ty: Ty,
    root_indices: usize,
    rest: &[(String, usize)],
) -> Option<Vec<SvSemanticMember>> {
    let mut cur = match peel_array_indices(root_ty, root_indices) {
        Some(ty) => ty,
        None => return Some(Vec::new()),
    };
    for (seg_name, seg_indices) in rest {
        let st = match &cur {
            Ty::Struct(st) => st,
            Ty::Packed(Packed {
                shape: Shape::Struct(st),
                ..
            }) => st,
            Ty::Array(_)
            | Ty::Dynamic(_)
            | Ty::Packed(Packed {
                shape: Shape::Array { .. },
                ..
            }) => return Some(Vec::new()),
            _ => return Some(Vec::new()),
        };
        let member = st
            .members
            .iter()
            .find(|m| m.name.as_ref() == seg_name.as_str())?;
        cur = match peel_array_indices(member.ty.clone(), *seg_indices) {
            Some(ty) => ty,
            None => return Some(Vec::new()),
        };
    }
    match &cur {
        Ty::Struct(st)
        | Ty::Packed(Packed {
            shape: Shape::Struct(st),
            ..
        }) => Some(
            st.members
                .iter()
                .map(|m| SvSemanticMember {
                    name: m.name.to_string(),
                    kind: crate::SvCompletionKind::Field,
                    detail: format_ty_detail(&m.ty),
                })
                .collect(),
        ),
        Ty::Array(_)
        | Ty::Dynamic(_)
        | Ty::Packed(Packed {
            shape: Shape::Array { .. },
            ..
        }) => Some(Vec::new()),
        _ => Some(Vec::new()),
    }
}

fn interface_modport_members<'a>(
    hir: &'a astli::sema::Hir,
    scope: astli::sema::ScopeId,
    mp_name: &str,
) -> Option<HashSet<&'a str>> {
    hir[scope].members.iter().find_map(|member| {
        let &Member::Declare(sym_id) = member else {
            return None;
        };
        if hir[sym_id].name.text.as_ref() != mp_name {
            return None;
        }
        let SymbolKind::Modport(items) = &hir[sym_id].kind else {
            return None;
        };
        Some(items.iter().map(|item| item.name.text.as_ref()).collect())
    })
}

fn is_nested_lexical_scope_kind(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::PROCEDURAL_BLOCK
            | SyntaxKind::BLOCK
            | SyntaxKind::FUNCTION_DECL
            | SyntaxKind::TASK_DECL
            | SyntaxKind::FOR_STMT
            | SyntaxKind::FOREACH_STMT
            | SyntaxKind::IF_STMT
            | SyntaxKind::CASE_STMT
            | SyntaxKind::CASE_ITEM
            | SyntaxKind::CLASS_DECL
            | SyntaxKind::CLOCKING_DECL
            | SyntaxKind::COVERGROUP_DECL
            | SyntaxKind::PROPERTY_DECL
            | SyntaxKind::SEQUENCE_DECL
            | SyntaxKind::MODULE_DECL
            | SyntaxKind::INTERFACE_DECL
            | SyntaxKind::PACKAGE_DECL
            | SyntaxKind::PROGRAM_DECL
            | SyntaxKind::CHECKER_DECL
    )
}

/// Returns the lexical scope nesting depth of a declaration at `decl_offset` inside `unit_node`
/// if and only if every scope-introducing CST ancestor of `decl_offset` beneath `unit_node`
/// also encloses `cursor` (preventing declarations in closed sibling blocks/functions/generate
/// arms from leaking into later blocks or outer scopes).
fn lexical_scope_depth(unit_node: &SyntaxNode, decl_offset: u32, cursor: usize) -> Option<usize> {
    let decl_pos = TextSize::from(decl_offset);
    let cursor_pos = TextSize::from(cursor.min(u32::MAX as usize) as u32);
    if !unit_node.text_range().contains(decl_pos) {
        return None;
    }
    let mut depth = 0usize;
    let mut current = unit_node.clone();
    loop {
        let next = current
            .children()
            .find(|child| child.text_range().contains(decl_pos));
        let Some(child) = next else {
            break;
        };
        if is_nested_lexical_scope_kind(child.kind()) {
            if !child.text_range().contains_inclusive(cursor_pos) {
                return None;
            }
            if child.kind() == SyntaxKind::IF_STMT {
                // Separate `then` and `else` arms when either arm is written without `begin..end`.
                let else_between = child.children_with_tokens().any(|el| {
                    let SyntaxElement::Token(tok) = el else {
                        return false;
                    };
                    if tok.kind() != SyntaxKind::ELSE_KW {
                        return false;
                    }
                    let else_start = tok.text_range().start();
                    let else_end = tok.text_range().end();
                    (decl_pos < else_start && cursor_pos >= else_end)
                        || (cursor_pos < else_start && decl_pos >= else_end)
                });
                if else_between {
                    return None;
                }
            }
            depth += 1;
        }
        current = child;
    }
    Some(depth)
}

fn format_ty_detail(ty: &Ty) -> Option<String> {
    match ty {
        Ty::Packed(packed) => {
            let signed = if packed.signed { " signed" } else { "" };
            match &packed.shape {
                Shape::Scalar => Some(if packed.four_state {
                    format!("logic{signed}")
                } else {
                    format!("bit{signed}")
                }),
                Shape::Vector { left, right } => Some(format!(
                    "{}{signed} [{left}:{right}]",
                    if packed.four_state { "logic" } else { "bit" }
                )),
                Shape::Struct(st) => Some(
                    st.name
                        .as_deref()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("struct packed [{}]", packed.width)),
                ),
                Shape::Enum(en) => Some(
                    en.name
                        .as_deref()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("enum [{}]", packed.width)),
                ),
                Shape::Array { .. } => {
                    let dims = format_packed_width_label(packed).unwrap_or_default();
                    Some(format!(
                        "{}{signed} {dims}",
                        if packed.four_state { "logic" } else { "bit" }
                    ))
                }
            }
        }
        Ty::Struct(st) => Some(
            st.name
                .as_deref()
                .map(str::to_owned)
                .unwrap_or_else(|| "struct".to_owned()),
        ),
        Ty::Array(arr) => {
            let elem = format_ty_detail(&arr.element).unwrap_or_else(|| "array".to_owned());
            Some(format!("{elem} [{}:{}]", arr.left, arr.right))
        }
        Ty::Dynamic(dyn_ty) => {
            let elem = format_ty_detail(&dyn_ty.element).unwrap_or_else(|| "array".to_owned());
            Some(format!("{elem} []"))
        }
        Ty::Real { short: true } => Some("shortreal".to_owned()),
        Ty::Real { short: false } => Some("real".to_owned()),
        Ty::String => Some("string".to_owned()),
        Ty::Class(cls) => Some(cls.name.to_string()),
        Ty::Null | Ty::Unknown => None,
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SvElaboratedWaveformMeta {
    pub(crate) signed_signals: HashSet<String>,
    pub(crate) enum_signals: HashMap<String, crate::SvWaveformEnum>,
    pub(crate) param_values: HashMap<String, u64>,
    pub(crate) unit_param_values: HashMap<String, u64>,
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

fn value_to_i128(value: &Value) -> Option<i128> {
    let bits = sv_bits(value)?;
    let width = bits.bits.len();
    if width == 0 || width > 128 || (!bits.signed && width == 128 && bits.bits[127]) {
        return None;
    }
    let mut raw = 0u128;
    for (idx, &bit) in bits.bits.iter().enumerate() {
        if bit {
            raw |= 1u128 << idx;
        }
    }
    if bits.signed && bits.bits[width - 1] && width < 128 {
        raw |= !((1u128 << width) - 1);
    }
    Some(raw as i128)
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

/// Single-file signal extractor backed by `astli`'s single-file elaboration session.
/// Used as a fallback before full workspace-wide semantic elaboration completes.
pub fn extract_sv_module_signals(path: &Path, text: &str, module_name: &str) -> Vec<SvSignalInfo> {
    let source = SvSource {
        file: FileId(0),
        path: path.to_path_buf(),
        text: text.to_owned(),
    };
    SvElaborationSession::new(&[source], &[], &[])
        .and_then(|session| session.elaborate_single_file_signals(module_name))
        .unwrap_or_default()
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
