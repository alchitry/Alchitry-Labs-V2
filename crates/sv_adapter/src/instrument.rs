//! Unified post-translation SystemVerilog signal-bubbling & CST span-based
//! instrumentation pass.
//!
//! Operates on staged copies of all design HDL files (user/library `.sv`/`.v`
//! and Lucid-generated `.sv`) using `astli` elaboration + lossless Rowan CST
//! byte-span edits so arbitrary `SV <-> Lucid` nesting, parameterized modules,
//! ANSI / non-ANSI / portless headers, multi-module files, positional port
//! lists, and multi-instance declarations are handled safely.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::Arc,
};

use astli::{
    parse::{SyntaxTree, parse_expanded},
    preproc::{Build, Session},
    sema::{
        BodyId, ChildEntry, Design, Elaboration, EntryKind, Hierarchy, Member, Packed, Shape,
        SymbolKind, Ty,
    },
    syntax::{
        SyntaxKind, SyntaxNode, SyntaxToken,
        ast::{self, AstNode},
    },
    text::{Origins, Span, clean},
};
use text_size::TextRange;

use crate::{OverlayReader, SvSource};

/// One staged `.sv`/`.v` file participating in build-time instrumentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedSvFile {
    /// Staged file name inside `build/source/` (e.g. `"3_alu.sv"` or `"alchitry_top.sv"`).
    pub staged_name: String,
    /// Original path used for `astli` include resolution / diagnostics.
    pub path: PathBuf,
    /// File text (mutated in-place by [`apply_sv_instrumentation`]).
    pub text: String,
}

/// One requested tapped signal path from `DebugConfig`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvTapRequest {
    pub path: String,
    pub explicit_width: Option<u32>,
}

/// Resolved signal metadata returned by [`plan_sv_instrumentation`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvResolvedSignal {
    pub path: String,
    pub width: u32,
    pub signed: bool,
}

/// Specification for planning unified SV+Lucid instrumentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvInstrumentPlanSpec {
    pub top_module: String,
    pub clock_path: String,
    pub reset_path: Option<String>,
    pub signals: Vec<SvTapRequest>,
}

/// Context passed to the top-module glue generator callback.
#[derive(Clone, Debug)]
pub struct SvTopGlueContext<'a> {
    pub clk_sv: &'a str,
    pub rst_sv: &'a str,
    pub bus_expr: &'a str,
    pub top_is_dot_v: bool,
}

/// Unique identifier for a concrete elaborated instance in the instrumentation tree.
type InstPathKey = String;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum TapExprPlan {
    Local(String),
    ChildSlice {
        child_wire: String,
        child_total_width: u32,
        lsb: u32,
        width: u32,
    },
}

impl TapExprPlan {
    fn render(&self) -> String {
        match self {
            Self::Local(expr) => expr.clone(),
            Self::ChildSlice {
                child_wire,
                child_total_width,
                lsb,
                width,
            } => {
                if *lsb == 0 && *width == *child_total_width {
                    child_wire.clone()
                } else if *width == 1 {
                    format!("{child_wire}[{lsb}]")
                } else {
                    format!("{child_wire}[{}:{lsb}]", lsb + width - 1)
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct TapEntryPlan {
    local_path: String,
    width: u32,
    lsb: u32,
    expr: TapExprPlan,
}

/// Describes one concrete child instance connection needed inside a parent module.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ChildConnectionPlan {
    /// Original SV instance name inside parent module.
    inst_name: String,
    /// Relative path inside the parent module including any enclosing generate-block labels
    /// (e.g. `u_sub` or `g_fast.u_sub`), uniquely identifying this instance within the parent.
    scoped_inst_path: String,
    /// Path key of this child instance (for matching its target module / clone).
    child_key: InstPathKey,
    /// Exact original module type name in parent source before any rewrite.
    orig_module: String,
    /// Concrete target module name to instantiate (after wrapper direct-bind or clone-on-conflict).
    target_module: String,
    /// Whether to strip `#(...)` parameter overrides (true when direct-binding a monomorphized Lucid wrapper).
    strip_params: bool,
    /// Optional data tap port connection (`(wire_name, width)`).
    data_tap: Option<(String, u32)>,
    /// Optional dedicated 1-bit clock tap port connection (`wire_name`).
    clk_tap: Option<String>,
    /// Optional dedicated 1-bit reset tap port connection (`wire_name`).
    rst_tap: Option<String>,
    /// Source file index and byte range of the instance name token in the parent file.
    inst_file_idx: usize,
    inst_name_range: TextRange,
    /// Ordered port names of the child module (for positional -> named port conversion if needed).
    child_port_names: Vec<String>,
}

/// Tap signature for a single concrete module instance (used to detect conflicts and decide cloning).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ModuleTapSignature {
    data_entries: Vec<TapEntryPlan>,
    data_width: u32,
    clk_expr: Option<String>,
    rst_expr: Option<String>,
    child_connections: Vec<ChildSigEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ChildSigEntry {
    scoped_inst_path: String,
    target_module: String,
    strip_params: bool,
    data_tap: Option<(String, u32)>,
    clk_tap: Option<String>,
    rst_tap: Option<String>,
}

/// Planned instrumentation for a single concrete instance node in the elaborated tree.
#[derive(Clone, Debug)]
struct InstanceNodePlan {
    /// Concrete SV module definition name (already unwrapped from Lucid dispatch wrapper if applicable).
    module_name: String,
    /// Index into `files` where `module_name` is declared.
    file_idx: usize,
    /// Byte range of `module_name` in its file (to match the exact `ModuleDecl` in multi-module files).
    def_name_range: TextRange,
    /// Data tap entries bubbled out of this instance.
    data_entries: Vec<TapEntryPlan>,
    data_width: u32,
    /// Dedicated 1-bit clock expression bubbled out of this instance (`__alchitry_dbg_clk`).
    clk_expr: Option<String>,
    /// Dedicated 1-bit reset expression bubbled out of this instance (`__alchitry_dbg_rst`).
    rst_expr: Option<String>,
    /// Child connections required inside this instance's module body.
    child_connections: BTreeMap<String, ChildConnectionPlan>,
    /// Final emitted SV module name for this instance (either `module_name` or a clone `module_name__alchitry_dbg_N`).
    final_module_name: String,
}

/// Opaque plan produced by [`plan_sv_instrumentation`] and consumed by [`apply_sv_instrumentation`].
#[derive(Clone, Debug)]
pub struct SvInstrumentationPlan {
    pub top_module: String,
    pub top_file_idx: usize,
    pub top_def_name_range: TextRange,
    pub resolved_signals: Vec<SvResolvedSignal>,
    top_signal_exprs: Vec<TapExprPlan>,
    top_clk_expr: String,
    top_rst_expr: String,
    /// Ordered list of concrete module variants to emit/edit.
    module_edits: Vec<ModuleEditPlan>,
}

#[derive(Clone, Debug)]
struct ModuleEditPlan {
    orig_module: String,
    final_module: String,
    file_idx: usize,
    def_name_range: TextRange,
    is_clone: bool,
    data_width: u32,
    data_concat_expr: Option<String>,
    clk_expr: Option<String>,
    rst_expr: Option<String>,
    child_connections: Vec<ChildConnectionPlan>,
}

/// Plans unified SV+Lucid signal bubbling and resolves exact bit widths across
/// arbitrary `SV <-> Lucid` hierarchies without modifying `files` yet.
pub fn plan_sv_instrumentation(
    files: &[StagedSvFile],
    headers: &[SvSource],
    spec: &SvInstrumentPlanSpec,
    lucid_resolver: &dyn Fn(&str, &str) -> Option<String>,
) -> Result<SvInstrumentationPlan, String> {
    if spec.signals.is_empty() {
        return Err("cannot instrument debugger with zero tapped signals".to_owned());
    }
    match catch_unwind(AssertUnwindSafe(|| {
        plan_inner(files, headers, spec, lucid_resolver)
    })) {
        Ok(res) => res,
        Err(_) => Err(
            "SystemVerilog debugger instrumentation planner encountered an internal astli panic"
                .to_owned(),
        ),
    }
}

/// Applies a previously computed [`SvInstrumentationPlan`] directly onto `files`
/// using lossless `astli` CST byte-span edits.
pub fn apply_sv_instrumentation(
    files: &mut [StagedSvFile],
    plan: &SvInstrumentationPlan,
    build_top_glue: &dyn Fn(&SvTopGlueContext<'_>) -> Result<String, String>,
) -> Result<(), String> {
    match catch_unwind(AssertUnwindSafe(|| {
        apply_inner(files, plan, build_top_glue)
    })) {
        Ok(res) => res,
        Err(_) => Err(
            "SystemVerilog debugger instrumentation rewriter encountered an internal astli panic"
                .to_owned(),
        ),
    }
}

struct ElabContext {
    origins: Origins,
    design: Arc<Design>,
    elaboration: Elaboration,
    hierarchy: Hierarchy,
    file_idx_by_path: HashMap<PathBuf, usize>,
}

impl ElabContext {
    fn build(
        files: &[StagedSvFile],
        headers: &[SvSource],
        top_module: &str,
    ) -> Result<(Self, usize), String> {
        let mut sv_sources: Vec<SvSource> = Vec::with_capacity(files.len());
        let mut file_idx_by_path: HashMap<PathBuf, usize> = HashMap::new();
        for (idx, f) in files.iter().enumerate() {
            let staged_path = PathBuf::from(&f.staged_name);
            let source_path = if f.path.as_os_str().is_empty() {
                staged_path.clone()
            } else {
                f.path.clone()
            };
            file_idx_by_path.insert(clean(&staged_path), idx);
            file_idx_by_path.insert(clean(&source_path), idx);
            sv_sources.push(SvSource {
                file: alchitry_diagnostics::FileId(idx as u32),
                path: source_path,
                text: f.text.clone(),
            });
        }

        let reader = OverlayReader::new(sv_sources.iter().chain(headers));
        let mut build = Build::new().include_files(
            sv_sources
                .iter()
                .chain(headers)
                .map(|s| s.path.clone())
                .collect::<Vec<_>>(),
        );
        let mut include_dirs = Vec::new();
        for source in sv_sources.iter().chain(headers) {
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
        let session_files: Vec<_> = sv_sources
            .iter()
            .map(|s| session.add(s.path.clone(), s.text.clone()))
            .collect();

        let mut hirs = Vec::with_capacity(session_files.len());
        for sf in &session_files {
            let expanded = session.expand(*sf);
            let parsed = parse_expanded(&session, &expanded.tokens);
            hirs.push(Arc::new(astli::sema::lower(&parsed)));
        }
        let origins = session.into_origins();
        let design = Arc::new(Design::new(hirs));
        let elaboration = Elaboration::new(Arc::clone(&design));

        let top_def = design
            .definition(top_module)
            .ok_or_else(|| format!("top module `{top_module}` not found in staged HDL sources"))?;
        let top_body = elaboration
            .body(top_def)
            .ok_or_else(|| format!("failed to elaborate top module `{top_module}`"))?;
        let hierarchy = Hierarchy::new(&elaboration, &[top_body]);
        let root_idx = *hierarchy
            .tops
            .first()
            .ok_or_else(|| format!("elaboration hierarchy missing top `{top_module}`"))?;

        Ok((
            Self {
                origins,
                design,
                elaboration,
                hierarchy,
                file_idx_by_path,
            },
            root_idx,
        ))
    }

    fn verify_spelled_in_file(&self, span: Span, what: &str) -> Result<(usize, TextRange), String> {
        if self.origins.placed_by(span.src_id).is_some() {
            return Err(format!(
                "cannot instrument {what}: declaration/instantiation originates inside a preprocessor macro expansion"
            ));
        }
        if self.origins.included_from(span.src_id).is_some() {
            return Err(format!(
                "cannot instrument {what}: declaration/instantiation originates inside an `include header file"
            ));
        }
        let path = self
            .origins
            .path(span.src_id)
            .ok_or_else(|| format!("cannot locate source file for {what}"))?;
        let &file_idx = self
            .file_idx_by_path
            .get(&clean(path))
            .ok_or_else(|| format!("source file `{}` for {what} is not staged", path.display()))?;
        Ok((file_idx, TextRange::new(span.start.into(), span.end.into())))
    }

    /// Detects if `body_idx` is a `lucid_sv` monomorphization dispatch wrapper
    /// (`generate if (...) begin : gen_m0 <concrete_spec> u_mono (...); end`).
    /// Returns `Some((concrete_module_name, concrete_body_idx))` when matched.
    fn unwrap_lucid_dispatch_wrapper(&self, body_idx: usize) -> Option<(String, usize)> {
        let entry = self.hierarchy.bodies.get(body_idx)?;
        if entry.children.len() != 1 {
            return None;
        }
        let ChildEntry {
            name: block_name,
            kind: EntryKind::Block { children },
        } = &entry.children[0]
        else {
            return None;
        };
        if !block_name.starts_with("gen_m") || children.len() != 1 {
            return None;
        }
        let ChildEntry {
            name: inst_name,
            kind:
                EntryKind::Instance {
                    definition,
                    body: Some(inner_body),
                    ..
                },
        } = &children[0]
        else {
            return None;
        };
        if inst_name.as_ref() != "u_mono" {
            return None;
        }
        Some((definition.to_string(), *inner_body))
    }

    fn body_port_names(&self, body_idx: usize) -> Vec<String> {
        let Some(entry) = self.hierarchy.bodies.get(body_idx) else {
            return Vec::new();
        };
        let Some(def) = &entry.definition else {
            return Vec::new();
        };
        def.ports
            .iter()
            .map(|p| match p {
                astli::sema::PortEntry::Data { name, .. }
                | astli::sema::PortEntry::Interface { name, .. } => name.to_string(),
            })
            .collect()
    }

    fn body_def_location(
        &self,
        body_idx: usize,
        mod_name: &str,
    ) -> Result<(usize, TextRange), String> {
        let entry = self
            .hierarchy
            .bodies
            .get(body_idx)
            .ok_or_else(|| format!("missing elaborated body for `{mod_name}`"))?;
        let def = entry
            .definition
            .as_ref()
            .ok_or_else(|| format!("missing definition entry for `{mod_name}`"))?;
        self.verify_spelled_in_file(def.at.1, &format!("module `{mod_name}`"))
    }
}

#[derive(Clone, Debug)]
struct MatchedChild<'a> {
    inst_name: String,
    scoped_inst_path: String,
    orig_module: String,
    body_idx: usize,
    at_span: Span,
    in_generate_for: bool,
    remaining_path: &'a str,
}

/// Finds a child instance matching the prefix of `rem_path` inside `children`,
/// supporting explicit generate block labels (`g_fast.u_sub`) as well as
/// transparent lookup into active non-loop `generate if` blocks.
fn find_matching_child<'a>(
    children: &'a [ChildEntry],
    rem_path: &'a str,
    block_prefix: &str,
    in_generate_for: bool,
) -> Result<Option<MatchedChild<'a>>, String> {
    let Some((first_seg, rest)) = rem_path.split_once('.') else {
        return Ok(None);
    };

    // 1. Direct instance or generate block matching `first_seg`.
    for child in children {
        match &child.kind {
            EntryKind::Instance {
                definition,
                body,
                dims,
                at,
                ..
            } => {
                let seg_base = first_seg.split('[').next().unwrap_or(first_seg);
                if child.name.as_ref() == seg_base {
                    // `astli` uses `Some(&[])` for scalar instances; `Some(non_empty)` is an
                    // arrayed instance and `None` means dimensions could not be evaluated.
                    let is_arrayed = dims.as_deref() != Some(&[]);
                    if first_seg.contains('[') || is_arrayed {
                        return Err(format!(
                            "tapping signals inside arrayed instance `{first_seg}` (module `{definition}`) is not yet supported"
                        ));
                    }
                    let Some(body_idx) = *body else {
                        return Err(format!(
                            "cannot tap into `{rem_path}`: module `{definition}` body was not elaborated"
                        ));
                    };
                    let scoped_inst_path = if block_prefix.is_empty() {
                        child.name.to_string()
                    } else {
                        format!("{block_prefix}.{}", child.name)
                    };
                    return Ok(Some(MatchedChild {
                        inst_name: child.name.to_string(),
                        scoped_inst_path,
                        orig_module: definition.to_string(),
                        body_idx,
                        at_span: at.1,
                        in_generate_for,
                        remaining_path: rest,
                    }));
                }
            }
            EntryKind::Missing { definition, .. } => {
                let seg_base = first_seg.split('[').next().unwrap_or(first_seg);
                if child.name.as_ref() == seg_base {
                    return Err(format!(
                        "cannot tap into `{rem_path}`: child module `{definition}` (instance `{seg_base}`) is an external/primitive/IP module with no staged RTL source"
                    ));
                }
            }
            EntryKind::Block { children: inner } => {
                if child.name.as_ref() == first_seg {
                    let is_loop = child.name.contains('[');
                    let next_prefix = if block_prefix.is_empty() {
                        child.name.to_string()
                    } else {
                        format!("{block_prefix}.{}", child.name)
                    };
                    return find_matching_child(
                        inner,
                        rest,
                        &next_prefix,
                        in_generate_for || is_loop,
                    );
                }
            }
            EntryKind::Gate { .. } | EntryKind::Undecided => {}
        }
    }

    // 2. Transparent lookup inside active non-loop generate blocks (for legacy flat paths).
    let mut transparent_matches = Vec::new();
    for child in children {
        if let EntryKind::Block { children: inner } = &child.kind {
            let is_loop = child.name.contains('[');
            if !is_loop {
                let next_prefix = if block_prefix.is_empty() {
                    child.name.to_string()
                } else {
                    format!("{block_prefix}.{}", child.name)
                };
                if let Some(found) =
                    find_matching_child(inner, rem_path, &next_prefix, in_generate_for)?
                {
                    transparent_matches.push(found);
                }
            }
        }
    }
    if transparent_matches.len() == 1 {
        return Ok(transparent_matches.into_iter().next());
    }

    Ok(None)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TapChannel {
    Data,
    Clock,
    Reset,
}

fn plan_inner(
    files: &[StagedSvFile],
    headers: &[SvSource],
    spec: &SvInstrumentPlanSpec,
    lucid_resolver: &dyn Fn(&str, &str) -> Option<String>,
) -> Result<SvInstrumentationPlan, String> {
    let (ctx, root_idx) = ElabContext::build(files, headers, &spec.top_module)?;
    let (top_file_idx, top_def_name_range) = ctx.body_def_location(root_idx, &spec.top_module)?;

    let mut nodes: BTreeMap<InstPathKey, InstanceNodePlan> = BTreeMap::new();
    nodes.insert(
        String::new(),
        InstanceNodePlan {
            module_name: spec.top_module.clone(),
            file_idx: top_file_idx,
            def_name_range: top_def_name_range,
            data_entries: Vec::new(),
            data_width: 0,
            clk_expr: None,
            rst_expr: None,
            child_connections: BTreeMap::new(),
            final_module_name: spec.top_module.clone(),
        },
    );

    // 1. Plan every tapped signal.
    let mut resolved_signals = Vec::with_capacity(spec.signals.len());
    let mut top_signal_exprs = Vec::with_capacity(spec.signals.len());

    for req in &spec.signals {
        let (expr, width, signed) = plan_path_in_body(
            &ctx,
            "",
            root_idx,
            &spec.top_module,
            &req.path,
            req.explicit_width,
            TapChannel::Data,
            lucid_resolver,
            &mut nodes,
            0,
        )?;
        resolved_signals.push(SvResolvedSignal {
            path: req.path.clone(),
            width,
            signed,
        });
        top_signal_exprs.push(expr);
    }

    // 2. Plan clock (dedicated 1-bit tap port if inside a submodule, never packed in probe bus).
    let (clk_plan, clk_width, _) = plan_path_in_body(
        &ctx,
        "",
        root_idx,
        &spec.top_module,
        &spec.clock_path,
        None,
        TapChannel::Clock,
        lucid_resolver,
        &mut nodes,
        0,
    )?;
    if clk_width != 1 {
        return Err(format!(
            "debugger capture clock `{}` must be 1 bit wide (resolved to {clk_width} bits)",
            spec.clock_path
        ));
    }
    let top_clk_expr = clk_plan.render();

    // 3. Plan optional reset (dedicated 1-bit tap port if inside a submodule).
    let top_rst_expr = if let Some(reset_path) = spec.reset_path.as_deref() {
        let (rst_plan, rst_width, _) = plan_path_in_body(
            &ctx,
            "",
            root_idx,
            &spec.top_module,
            reset_path,
            None,
            TapChannel::Reset,
            lucid_resolver,
            &mut nodes,
            0,
        )?;
        if rst_width != 1 {
            return Err(format!(
                "debugger reset `{reset_path}` must be 1 bit wide (resolved to {rst_width} bits)"
            ));
        }
        rst_plan.render()
    } else {
        "1'b0".to_owned()
    };

    // 4. Finalize ChildSlice total_width values now that all signals have been planned.
    let node_widths: HashMap<InstPathKey, u32> = nodes
        .iter()
        .map(|(k, n)| (k.clone(), n.data_width))
        .collect();
    for node in nodes.values_mut() {
        for conn in node.child_connections.values_mut() {
            if let Some((_, w)) = &mut conn.data_tap
                && let Some(&total) = node_widths.get(&conn.child_key)
            {
                *w = total;
            }
        }
        let wire_to_total: HashMap<String, u32> = node
            .child_connections
            .values()
            .filter_map(|c| c.data_tap.as_ref().map(|(wname, tw)| (wname.clone(), *tw)))
            .collect();
        for entry in &mut node.data_entries {
            if let TapExprPlan::ChildSlice {
                child_wire,
                child_total_width,
                ..
            } = &mut entry.expr
                && let Some(&total) = wire_to_total.get(child_wire)
            {
                *child_total_width = total;
            }
        }
    }
    let top_wire_to_total: HashMap<String, u32> = nodes
        .get("")
        .map(|top| {
            top.child_connections
                .values()
                .filter_map(|c| c.data_tap.as_ref().map(|(wname, tw)| (wname.clone(), *tw)))
                .collect()
        })
        .unwrap_or_default();
    for expr in &mut top_signal_exprs {
        if let TapExprPlan::ChildSlice {
            child_wire,
            child_total_width,
            ..
        } = expr
            && let Some(&total) = top_wire_to_total.get(child_wire)
        {
            *child_total_width = total;
        }
    }

    // 5. Bottom-up clone-on-conflict resolution!
    // Process deepest instances first so a parent's signature includes its children's final module names.
    let mut keys_by_depth: Vec<InstPathKey> = nodes.keys().cloned().collect();
    keys_by_depth.sort_by(|a, b| {
        let da = if a.is_empty() {
            0
        } else {
            a.split('.').count()
        };
        let db = if b.is_empty() {
            0
        } else {
            b.split('.').count()
        };
        db.cmp(&da).then_with(|| a.cmp(b))
    });

    // Any module instantiated anywhere with wildcard port connections (`.*`) cannot safely
    // receive new output ports in-place without breaking untouched sibling `.*` instances.
    // Force a dedicated clone (`<mod>__alchitry_dbg_N`) for tapped instances of such modules.
    let wildcard_modules = collect_wildcard_instantiated_modules(files);

    // Maps `orig_module` -> list of `(signature, final_module_name)`.
    let mut module_variants: BTreeMap<String, Vec<(ModuleTapSignature, String)>> = BTreeMap::new();
    let mut module_edits_map: BTreeMap<String, ModuleEditPlan> = BTreeMap::new();

    for key in keys_by_depth {
        // First update child_connections inside `key` to point to each child's resolved `final_module_name`.
        let child_finals: Vec<(String, String)> = nodes[&key]
            .child_connections
            .iter()
            .map(|(scoped_path, conn)| {
                let target = nodes
                    .get(&conn.child_key)
                    .map(|cn| cn.final_module_name.clone())
                    .unwrap_or_else(|| conn.target_module.clone());
                (scoped_path.clone(), target)
            })
            .collect();
        if let Some(node) = nodes.get_mut(&key) {
            for (scoped_path, target) in child_finals {
                if let Some(conn) = node.child_connections.get_mut(&scoped_path) {
                    conn.target_module = target;
                }
            }
        }

        let node = nodes[&key].clone();
        let is_top = key.is_empty();
        let sig = ModuleTapSignature {
            data_entries: node.data_entries.clone(),
            data_width: node.data_width,
            clk_expr: node.clk_expr.clone(),
            rst_expr: node.rst_expr.clone(),
            child_connections: node
                .child_connections
                .values()
                .map(|c| ChildSigEntry {
                    scoped_inst_path: c.scoped_inst_path.clone(),
                    target_module: c.target_module.clone(),
                    strip_params: c.strip_params,
                    data_tap: c.data_tap.clone(),
                    clk_tap: c.clk_tap.clone(),
                    rst_tap: c.rst_tap.clone(),
                })
                .collect(),
        };

        let force_clone = wildcard_modules.contains(&node.module_name);
        let (final_name, is_clone) = if is_top {
            (node.module_name.clone(), false)
        } else {
            let variants = module_variants.entry(node.module_name.clone()).or_default();
            if let Some((_, existing_name)) = variants.iter().find(|(s, _)| s == &sig) {
                (existing_name.clone(), existing_name != &node.module_name)
            } else if variants.is_empty() && !force_clone {
                let name = node.module_name.clone();
                variants.push((sig.clone(), name.clone()));
                (name, false)
            } else {
                let clone_idx = if force_clone {
                    variants.len()
                } else {
                    variants.len() - 1
                };
                let clone_name = format!("{}__alchitry_dbg_{clone_idx}", node.module_name);
                variants.push((sig.clone(), clone_name.clone()));
                (clone_name, true)
            }
        };

        if let Some(n) = nodes.get_mut(&key) {
            n.final_module_name = final_name.clone();
        }

        module_edits_map
            .entry(final_name.clone())
            .or_insert_with(|| {
                let data_concat_expr = if node.data_entries.is_empty() {
                    None
                } else if node.data_entries.len() == 1 {
                    Some(node.data_entries[0].expr.render())
                } else {
                    let terms: Vec<String> = node
                        .data_entries
                        .iter()
                        .rev()
                        .map(|e| e.expr.render())
                        .collect();
                    Some(format!("{{{}}}", terms.join(", ")))
                };
                ModuleEditPlan {
                    orig_module: node.module_name.clone(),
                    final_module: final_name,
                    file_idx: node.file_idx,
                    def_name_range: node.def_name_range,
                    is_clone,
                    data_width: node.data_width,
                    data_concat_expr,
                    clk_expr: node.clk_expr.clone(),
                    rst_expr: node.rst_expr.clone(),
                    child_connections: node.child_connections.values().cloned().collect(),
                }
            });
    }

    Ok(SvInstrumentationPlan {
        top_module: spec.top_module.clone(),
        top_file_idx,
        top_def_name_range,
        resolved_signals,
        top_signal_exprs,
        top_clk_expr,
        top_rst_expr,
        module_edits: module_edits_map.into_values().collect(),
    })
}

#[allow(clippy::too_many_arguments)]
fn plan_path_in_body(
    ctx: &ElabContext,
    node_key: &str,
    body_idx: usize,
    mod_name: &str,
    rem_path: &str,
    explicit_width: Option<u32>,
    channel: TapChannel,
    lucid_resolver: &dyn Fn(&str, &str) -> Option<String>,
    nodes: &mut BTreeMap<InstPathKey, InstanceNodePlan>,
    depth: usize,
) -> Result<(TapExprPlan, u32, bool), String> {
    if depth > 32 {
        return Err(format!(
            "exceeded maximum hierarchy depth while bubbling `{rem_path}`"
        ));
    }

    let body_entry = ctx
        .hierarchy
        .bodies
        .get(body_idx)
        .ok_or_else(|| format!("elaborated body missing for module `{mod_name}`"))?;

    // First check if a Lucid parent module already exposes a synthesized local wire for `rem_path`
    // (such as `D_dff_q` or `M_inst_port` for child/IP/primitive ports that have no staged RTL).
    if let Some(mapped_in_parent) = lucid_resolver(mod_name, rem_path)
        && let Some((w, signed)) = resolve_sv_expr_width(ctx, body_entry.body, &mapped_in_parent)?
    {
        let width = explicit_width.unwrap_or(w);
        if width == 0 {
            return Err(format!(
                "debugger signal `{rem_path}` in module `{mod_name}` resolved to zero width"
            ));
        }
        return Ok((TapExprPlan::Local(mapped_in_parent), width, signed));
    }

    // Check if `rem_path` descends into a child instance.
    if let Some(matched) = find_matching_child(&body_entry.children, rem_path, "", false)? {
        if matched.in_generate_for {
            return Err(format!(
                "tapping signals inside `generate for` loop instance `{}` (module `{}`) is not yet supported",
                matched.scoped_inst_path, matched.orig_module
            ));
        }

        // Unwrap Lucid monomorphization dispatch wrapper if this child is one.
        let (target_mod, target_body_idx, strip_params) =
            if let Some((concrete_mod, concrete_body)) =
                ctx.unwrap_lucid_dispatch_wrapper(matched.body_idx)
            {
                (concrete_mod, concrete_body, true)
            } else {
                (matched.orig_module.clone(), matched.body_idx, false)
            };

        let (child_file_idx, child_def_range) =
            ctx.body_def_location(target_body_idx, &target_mod)?;
        let (inst_file_idx, inst_name_range) = ctx.verify_spelled_in_file(
            matched.at_span,
            &format!("instance `{}` in `{mod_name}`", matched.scoped_inst_path),
        )?;

        let child_key = if node_key.is_empty() {
            matched.scoped_inst_path.clone()
        } else {
            format!("{node_key}.{}", matched.scoped_inst_path)
        };

        nodes
            .entry(child_key.clone())
            .or_insert_with(|| InstanceNodePlan {
                module_name: target_mod.clone(),
                file_idx: child_file_idx,
                def_name_range: child_def_range,
                data_entries: Vec::new(),
                data_width: 0,
                clk_expr: None,
                rst_expr: None,
                child_connections: BTreeMap::new(),
                final_module_name: target_mod.clone(),
            });

        let (child_expr, width, signed) = plan_path_in_body(
            ctx,
            &child_key,
            target_body_idx,
            &target_mod,
            matched.remaining_path,
            explicit_width,
            channel,
            lucid_resolver,
            nodes,
            depth + 1,
        )?;

        let child_port_names = ctx.body_port_names(target_body_idx);

        match channel {
            TapChannel::Data => {
                let child_node = nodes.get_mut(&child_key).unwrap();
                let entry_lsb = if let Some(existing) = child_node
                    .data_entries
                    .iter()
                    .find(|e| e.local_path == matched.remaining_path && e.width == width)
                {
                    existing.lsb
                } else {
                    let lsb = child_node.data_width;
                    child_node.data_width = child_node
                        .data_width
                        .checked_add(width)
                        .ok_or_else(|| "child tap bus width overflow".to_owned())?;
                    child_node.data_entries.push(TapEntryPlan {
                        local_path: matched.remaining_path.to_owned(),
                        width,
                        lsb,
                        expr: child_expr,
                    });
                    lsb
                };

                let parent_node = nodes.get_mut(node_key).unwrap();
                let wire_name = parent_node
                    .child_connections
                    .get(&matched.scoped_inst_path)
                    .and_then(|c| c.data_tap.as_ref().map(|(w, _)| w.clone()))
                    .unwrap_or_else(|| {
                        allocate_parent_tap_wire(
                            parent_node,
                            "__alchitry_dbg_tap",
                            &matched.scoped_inst_path,
                        )
                    });
                let conn = parent_node
                    .child_connections
                    .entry(matched.scoped_inst_path.clone())
                    .or_insert_with(|| ChildConnectionPlan {
                        inst_name: matched.inst_name.clone(),
                        scoped_inst_path: matched.scoped_inst_path.clone(),
                        child_key: child_key.clone(),
                        orig_module: matched.orig_module.clone(),
                        target_module: target_mod.clone(),
                        strip_params,
                        data_tap: None,
                        clk_tap: None,
                        rst_tap: None,
                        inst_file_idx,
                        inst_name_range,
                        child_port_names,
                    });
                conn.data_tap = Some((wire_name.clone(), 0));

                return Ok((
                    TapExprPlan::ChildSlice {
                        child_wire: wire_name,
                        child_total_width: 0,
                        lsb: entry_lsb,
                        width,
                    },
                    width,
                    signed,
                ));
            }
            TapChannel::Clock => {
                let child_node = nodes.get_mut(&child_key).unwrap();
                let rendered = child_expr.render();
                if let Some(prev) = &child_node.clk_expr
                    && prev != &rendered
                {
                    return Err(format!(
                        "conflicting clock signals tapped inside instance `{child_key}`"
                    ));
                }
                child_node.clk_expr = Some(rendered);

                let parent_node = nodes.get_mut(node_key).unwrap();
                let wire_name = parent_node
                    .child_connections
                    .get(&matched.scoped_inst_path)
                    .and_then(|c| c.clk_tap.clone())
                    .unwrap_or_else(|| {
                        allocate_parent_tap_wire(
                            parent_node,
                            "__alchitry_dbg_clk",
                            &matched.scoped_inst_path,
                        )
                    });
                let conn = parent_node
                    .child_connections
                    .entry(matched.scoped_inst_path.clone())
                    .or_insert_with(|| ChildConnectionPlan {
                        inst_name: matched.inst_name.clone(),
                        scoped_inst_path: matched.scoped_inst_path.clone(),
                        child_key: child_key.clone(),
                        orig_module: matched.orig_module.clone(),
                        target_module: target_mod.clone(),
                        strip_params,
                        data_tap: None,
                        clk_tap: None,
                        rst_tap: None,
                        inst_file_idx,
                        inst_name_range,
                        child_port_names,
                    });
                conn.clk_tap = Some(wire_name.clone());
                return Ok((TapExprPlan::Local(wire_name), width, signed));
            }
            TapChannel::Reset => {
                let child_node = nodes.get_mut(&child_key).unwrap();
                let rendered = child_expr.render();
                if let Some(prev) = &child_node.rst_expr
                    && prev != &rendered
                {
                    return Err(format!(
                        "conflicting reset signals tapped inside instance `{child_key}`"
                    ));
                }
                child_node.rst_expr = Some(rendered);

                let parent_node = nodes.get_mut(node_key).unwrap();
                let wire_name = parent_node
                    .child_connections
                    .get(&matched.scoped_inst_path)
                    .and_then(|c| c.rst_tap.clone())
                    .unwrap_or_else(|| {
                        allocate_parent_tap_wire(
                            parent_node,
                            "__alchitry_dbg_rst",
                            &matched.scoped_inst_path,
                        )
                    });
                let conn = parent_node
                    .child_connections
                    .entry(matched.scoped_inst_path.clone())
                    .or_insert_with(|| ChildConnectionPlan {
                        inst_name: matched.inst_name.clone(),
                        scoped_inst_path: matched.scoped_inst_path.clone(),
                        child_key: child_key.clone(),
                        orig_module: matched.orig_module.clone(),
                        target_module: target_mod.clone(),
                        strip_params,
                        data_tap: None,
                        clk_tap: None,
                        rst_tap: None,
                        inst_file_idx,
                        inst_name_range,
                        child_port_names,
                    });
                conn.rst_tap = Some(wire_name.clone());
                return Ok((TapExprPlan::Local(wire_name), width, signed));
            }
        }
    }

    // Local signal inside `mod_name`: map Lucid names via `lucid_resolver`, or use SV expression directly.
    let sv_expr = lucid_resolver(mod_name, rem_path).unwrap_or_else(|| rem_path.trim().to_owned());
    let (resolved_w, signed) = resolve_sv_expr_width(ctx, body_entry.body, &sv_expr)?
        .ok_or_else(|| {
            format!(
                "debugger signal `{rem_path}` (SV `{sv_expr}`) was not found or has an unsupported/non-packed type in module `{mod_name}`"
            )
        })?;
    let width = explicit_width.unwrap_or(resolved_w);
    if width == 0 {
        return Err(format!(
            "debugger signal `{rem_path}` in module `{mod_name}` resolved to zero width"
        ));
    }
    Ok((TapExprPlan::Local(sv_expr), width, signed))
}

/// Resolves the packed bit width and signedness of a local SV signal expression
/// inside an elaborated `BodyId` (supporting bare identifiers, packed struct
/// member chains `pkt.hdr`, single-bit/element indices `vec[0]`, and constant
/// bit-slices `bus[7:0]`, `bus[0 +: 4]`, `bus[7 -: 4]`).
fn resolve_sv_expr_width(
    ctx: &ElabContext,
    body: BodyId,
    sv_expr: &str,
) -> Result<Option<(u32, bool)>, String> {
    let trimmed = sv_expr.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let (file, scope) = ctx.elaboration.scope(body);
    let hir = &ctx.design[file];

    // Parse base identifier + chain of `.field` and `[selector]` suffixes.
    let (base_ident, rest) = split_leading_ident(trimmed);
    if base_ident.is_empty() {
        return Ok(None);
    }

    // Look up `base_ident` in the module definition scope.
    let mut found_sym = None;
    for member in &hir[scope].members {
        let &Member::Declare(sym_id) = member else {
            continue;
        };
        let sym = &hir[sym_id];
        if sym.name.text.as_ref() == base_ident
            && matches!(
                sym.kind,
                SymbolKind::Port(_) | SymbolKind::Net(_) | SymbolKind::Variable(_)
            )
        {
            found_sym = Some(sym_id);
            break;
        }
    }
    let Some(sym_id) = found_sym else {
        return Ok(None);
    };

    let mut cur_ty = ctx.elaboration.type_of(body, sym_id);
    let mut cursor = rest.trim_start();

    while !cursor.is_empty() {
        if let Some(after_dot) = cursor.strip_prefix('.') {
            let (field_name, next_rest) = split_leading_ident(after_dot);
            if field_name.is_empty() {
                return Ok(None);
            }
            cur_ty = match &cur_ty {
                Ty::Packed(packed) => match &packed.shape {
                    Shape::Struct(st) => {
                        let Some(member) =
                            st.members.iter().find(|m| m.name.as_ref() == field_name)
                        else {
                            return Ok(None);
                        };
                        member.ty.clone()
                    }
                    _ => return Ok(None),
                },
                Ty::Struct(st) => {
                    let Some(member) = st.members.iter().find(|m| m.name.as_ref() == field_name)
                    else {
                        return Ok(None);
                    };
                    member.ty.clone()
                }
                _ => return Ok(None),
            };
            cursor = next_rest.trim_start();
        } else if let Some(after_open) = cursor.strip_prefix('[') {
            let Some(close) = after_open.find(']') else {
                return Ok(None);
            };
            let sel = after_open[..close].trim();
            cursor = after_open[close + 1..].trim_start();

            if let Some((_, len_s)) = sel.split_once("+:").or_else(|| sel.split_once("-:")) {
                let len = len_s.trim().replace('_', "").parse::<u32>().map_err(|_| {
                    format!("non-constant indexed part-select `[{sel}]` in `{sv_expr}`")
                })?;
                if len == 0 {
                    return Ok(None);
                }
                cur_ty = Ty::Packed(Packed::vector(len, false, true));
            } else if let Some((msb_s, lsb_s)) = sel.split_once(':') {
                let (Ok(msb), Ok(lsb)) = (
                    msb_s.trim().replace('_', "").parse::<i64>(),
                    lsb_s.trim().replace('_', "").parse::<i64>(),
                ) else {
                    return Err(format!("non-constant bit-slice `[{sel}]` in `{sv_expr}`"));
                };
                let slice_count = msb.abs_diff(lsb).saturating_add(1) as u32;
                cur_ty = match &cur_ty {
                    Ty::Packed(packed) => match &packed.shape {
                        Shape::Array { element, .. } => {
                            let w = slice_count.saturating_mul(element.width);
                            Ty::Packed(Packed::vector(w, false, packed.four_state))
                        }
                        _ => Ty::Packed(Packed::vector(slice_count, false, packed.four_state)),
                    },
                    _ => {
                        return Err(format!("cannot slice non-packed signal `{sv_expr}`"));
                    }
                };
            } else {
                // Single element or bit index `[k]`.
                cur_ty = match &cur_ty {
                    Ty::Array(arr) => arr.element.clone(),
                    Ty::Packed(packed) => Ty::Packed(packed.element()),
                    _ => return Ok(None),
                };
            }
        } else {
            return Ok(None);
        }
    }

    match cur_ty {
        Ty::Packed(packed) if packed.width > 0 => Ok(Some((packed.width, packed.signed))),
        Ty::Array(_) => Err(format!(
            "cannot tap entire unpacked array `{sv_expr}`; tap an individual element like `{sv_expr}[0]` instead"
        )),
        _ => Ok(None),
    }
}

fn split_leading_ident(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    if let Some(after_bs) = s.strip_prefix('\\') {
        let end = after_bs
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(after_bs.len());
        return (&after_bs[..end], &after_bs[end..]);
    }
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(s.len());
    (&s[..end], &s[end..])
}

fn sanitize_sv_ident_fragment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "inst".to_owned()
    } else {
        out
    }
}

fn allocate_parent_tap_wire(
    parent_node: &InstanceNodePlan,
    prefix: &str,
    scoped_inst_path: &str,
) -> String {
    let mut used: HashSet<&str> = HashSet::new();
    for conn in parent_node.child_connections.values() {
        if let Some((w, _)) = &conn.data_tap {
            used.insert(w.as_str());
        }
        if let Some(w) = &conn.clk_tap {
            used.insert(w.as_str());
        }
        if let Some(w) = &conn.rst_tap {
            used.insert(w.as_str());
        }
    }
    let base = format!("{prefix}_{}", sanitize_sv_ident_fragment(scoped_inst_path));
    if !used.contains(base.as_str()) {
        return base;
    }
    let mut suffix = 1usize;
    loop {
        let candidate = format!("{base}_{suffix}");
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
        suffix += 1;
    }
}

fn collect_wildcard_instantiated_modules(files: &[StagedSvFile]) -> HashSet<String> {
    let mut out = HashSet::new();
    for file in files {
        let tree = SyntaxTree::parse(file.path.clone(), file.text.clone());
        for inst_stmt in tree
            .root()
            .descendants()
            .filter_map(ast::Instantiation::cast)
        {
            let Some(type_ref) = inst_stmt.type_ref() else {
                continue;
            };
            let mod_name = type_ref
                .syntax()
                .text()
                .to_string()
                .trim()
                .trim_start_matches('\\')
                .to_owned();
            if mod_name.is_empty() {
                continue;
            }
            let has_wildcard = inst_stmt.instances().any(|inst| {
                inst.arg_list().is_some_and(|args| {
                    let mut prev_dot = false;
                    for tok in args
                        .syntax()
                        .descendants_with_tokens()
                        .filter_map(|e| e.into_token())
                        .filter(|t| !t.kind().is_trivia())
                    {
                        if prev_dot && tok.text() == "*" {
                            return true;
                        }
                        prev_dot = tok.kind() == SyntaxKind::DOT;
                    }
                    false
                })
            });
            if has_wildcard {
                out.insert(mod_name);
            }
        }
    }
    out
}

#[derive(Clone, Debug)]
struct TextEdit {
    start: usize,
    end: usize,
    replacement: String,
}

fn apply_edits(text: &str, mut edits: Vec<TextEdit>) -> Result<String, String> {
    edits.sort_by(|a, b| b.start.cmp(&a.start).then_with(|| b.end.cmp(&a.end)));
    let mut prev_start = text.len();
    for edit in &edits {
        if edit.start > edit.end || edit.end > text.len() {
            return Err("internal CST rewrite range out of bounds".to_owned());
        }
        if edit.end > prev_start {
            return Err("internal CST rewrite produced overlapping edits".to_owned());
        }
        prev_start = edit.start;
    }
    let mut out = text.to_owned();
    for edit in edits {
        out.replace_range(edit.start..edit.end, &edit.replacement);
    }
    Ok(out)
}

fn apply_inner(
    files: &mut [StagedSvFile],
    plan: &SvInstrumentationPlan,
    build_top_glue: &dyn Fn(&SvTopGlueContext<'_>) -> Result<String, String>,
) -> Result<(), String> {
    // Group module edits by file_idx: in-place edits and clones to append.
    let mut edits_by_file: BTreeMap<usize, Vec<TextEdit>> = BTreeMap::new();
    let mut appends_by_file: BTreeMap<usize, Vec<String>> = BTreeMap::new();

    // Pre-build top glue.
    let bus_terms: Vec<String> = plan
        .top_signal_exprs
        .iter()
        .rev()
        .map(TapExprPlan::render)
        .collect();
    let bus_expr = if bus_terms.len() == 1 {
        bus_terms[0].clone()
    } else {
        format!("{{{}}}", bus_terms.join(", "))
    };
    let top_is_dot_v = files.get(plan.top_file_idx).is_some_and(|f| {
        Path::new(&f.staged_name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("v"))
    });
    let top_glue = build_top_glue(&SvTopGlueContext {
        clk_sv: &plan.top_clk_expr,
        rst_sv: &plan.top_rst_expr,
        bus_expr: &bus_expr,
        top_is_dot_v,
    })?;

    for mod_edit in &plan.module_edits {
        let is_top = !mod_edit.is_clone
            && mod_edit.file_idx == plan.top_file_idx
            && mod_edit.orig_module == plan.top_module
            && mod_edit.def_name_range == plan.top_def_name_range;
        let file = files
            .get(mod_edit.file_idx)
            .ok_or_else(|| format!("invalid staged file index {}", mod_edit.file_idx))?;

        if mod_edit.is_clone {
            let cloned_text = build_cloned_module_text(file, mod_edit)?;
            appends_by_file
                .entry(mod_edit.file_idx)
                .or_default()
                .push(cloned_text);
        } else {
            let mod_edits =
                collect_module_edits(file, mod_edit, is_top.then_some(top_glue.as_str()))?;
            edits_by_file
                .entry(mod_edit.file_idx)
                .or_default()
                .extend(mod_edits);
        }
    }

    for (file_idx, file) in files.iter_mut().enumerate() {
        if let Some(edits) = edits_by_file.remove(&file_idx)
            && !edits.is_empty()
        {
            file.text = apply_edits(&file.text, edits)?;
        }
        if let Some(clones) = appends_by_file.remove(&file_idx) {
            for clone in clones {
                if !file.text.ends_with('\n') {
                    file.text.push('\n');
                }
                file.text.push('\n');
                file.text.push_str(&clone);
                if !file.text.ends_with('\n') {
                    file.text.push('\n');
                }
            }
        }
    }

    Ok(())
}

fn find_module_decl(
    tree: &SyntaxTree,
    mod_name: &str,
    name_range: TextRange,
) -> Option<ast::ModuleDecl> {
    let file = ast::SourceFile::cast(tree.root().clone())?;
    let mut fallback = None;
    for item in file.items() {
        if let ast::Item::ModuleDecl(module) = item
            && let Some(tok) = module.name()
            && clean_ident(&tok) == mod_name
        {
            if tok.text_range() == name_range {
                return Some(module);
            }
            if fallback.is_none() {
                fallback = Some(module);
            }
        }
    }
    fallback
}

fn build_cloned_module_text(
    file: &StagedSvFile,
    mod_edit: &ModuleEditPlan,
) -> Result<String, String> {
    let tree = SyntaxTree::parse(file.path.clone(), file.text.clone());
    let module = find_module_decl(&tree, &mod_edit.orig_module, mod_edit.def_name_range)
        .ok_or_else(|| {
            format!(
                "could not find CST node for module `{}`",
                mod_edit.orig_module
            )
        })?;
    let mod_range = module.syntax().text_range();
    let mod_start: usize = mod_range.start().into();
    let mod_end: usize = mod_range.end().into();
    let raw_mod = &file.text[mod_start..mod_end];

    // Collect body/port/instantiation edits first against the original file so
    // `def_name_range` and every `inst_name_range` stay aligned with original offsets.
    let mut file_edits = collect_module_edits(file, mod_edit, None)?;

    // Rename module header identifier.
    if let Some(name_tok) = module.name() {
        let s: usize = name_tok.text_range().start().into();
        let e: usize = name_tok.text_range().end().into();
        file_edits.push(TextEdit {
            start: s,
            end: e,
            replacement: mod_edit.final_module.clone(),
        });
    }
    // Rename optional `endmodule : <label>` closing identifier.
    if let Some(end_label) = find_endmodule_label(&module) {
        let s: usize = end_label.text_range().start().into();
        let e: usize = end_label.text_range().end().into();
        file_edits.push(TextEdit {
            start: s,
            end: e,
            replacement: mod_edit.final_module.clone(),
        });
    }

    let shifted: Vec<TextEdit> = file_edits
        .into_iter()
        .map(|edit| {
            if edit.start < mod_start || edit.end > mod_end {
                return Err("internal CST clone edit fell outside module bounds".to_owned());
            }
            Ok(TextEdit {
                start: edit.start - mod_start,
                end: edit.end - mod_start,
                replacement: edit.replacement,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    apply_edits(raw_mod, shifted)
}

fn find_endmodule_label(module: &ast::ModuleDecl) -> Option<SyntaxToken> {
    let colon = module.colon_token()?;
    let endmod = module.endmodule_token()?;
    if colon.text_range().start() < endmod.text_range().end() {
        return None;
    }
    let mut next = colon.next_token();
    while let Some(tok) = next {
        if tok.kind().is_trivia() {
            next = tok.next_token();
            continue;
        }
        if matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            return Some(tok);
        }
        return None;
    }
    None
}

fn collect_module_edits(
    file: &StagedSvFile,
    mod_edit: &ModuleEditPlan,
    top_glue: Option<&str>,
) -> Result<Vec<TextEdit>, String> {
    let tree = SyntaxTree::parse(file.path.clone(), file.text.clone());
    let module = find_module_decl(&tree, &mod_edit.orig_module, mod_edit.def_name_range)
        .ok_or_else(|| {
            format!(
                "could not find CST node for module `{}`",
                mod_edit.orig_module
            )
        })?;

    let mut edits: Vec<TextEdit> = Vec::new();
    let header_semi = module
        .semicolon_token()
        .ok_or_else(|| format!("module `{}` missing header `;`", mod_edit.orig_module))?;
    let body_start: usize = header_semi.text_range().end().into();
    let endmod_tok = module
        .endmodule_token()
        .ok_or_else(|| format!("module `{}` missing `endmodule`", mod_edit.orig_module))?;
    let endmod_start: usize = endmod_tok.text_range().start().into();

    // 1. Collect synthetic output ports for this child module.
    let mut tap_ports: Vec<(String, Option<u32>)> = Vec::new();
    if mod_edit.data_width > 0 && mod_edit.data_concat_expr.is_some() {
        tap_ports.push(("__alchitry_dbg_tap".to_owned(), Some(mod_edit.data_width)));
    }
    if mod_edit.clk_expr.is_some() {
        tap_ports.push(("__alchitry_dbg_clk".to_owned(), None));
    }
    if mod_edit.rst_expr.is_some() {
        tap_ports.push(("__alchitry_dbg_rst".to_owned(), None));
    }

    let mut body_prefix_decls = String::new();

    if !tap_ports.is_empty() {
        if let Some(port_list) = module.port_list() {
            let r_paren = port_list.r_paren_token().ok_or_else(|| {
                format!("module `{}` port list missing `)`", mod_edit.orig_module)
            })?;
            let close_pos: usize = r_paren.text_range().start().into();
            let existing_ports: Vec<ast::Port> = port_list.ports().collect();
            let is_non_ansi = is_non_ansi_port_list(&module, &existing_ports);

            let mut port_insert = String::new();
            for (idx, (pname, width_opt)) in tap_ports.iter().enumerate() {
                let needs_comma = !existing_ports.is_empty() || idx > 0;
                let comma = if needs_comma { "," } else { "" };
                if is_non_ansi {
                    port_insert.push_str(&format!("{comma}\n    {pname}"));
                    match width_opt {
                        Some(w) => body_prefix_decls
                            .push_str(&format!("\n    output wire [{w}-1:0] {pname};")),
                        None => body_prefix_decls.push_str(&format!("\n    output wire {pname};")),
                    }
                } else {
                    match width_opt {
                        Some(w) => port_insert
                            .push_str(&format!("{comma}\n    output wire [{w}-1:0] {pname}")),
                        None => port_insert.push_str(&format!("{comma}\n    output wire {pname}")),
                    }
                }
            }
            port_insert.push('\n');
            edits.push(TextEdit {
                start: close_pos,
                end: close_pos,
                replacement: port_insert,
            });
        } else {
            // Portless module (`module foo;`): insert `( ... )` right before the header `;`.
            let semi_start: usize = header_semi.text_range().start().into();
            let mut port_insert = String::from(" (\n");
            for (idx, (pname, width_opt)) in tap_ports.iter().enumerate() {
                let comma = if idx + 1 < tap_ports.len() { "," } else { "" };
                match width_opt {
                    Some(w) => {
                        port_insert.push_str(&format!("    output wire [{w}-1:0] {pname}{comma}\n"))
                    }
                    None => port_insert.push_str(&format!("    output wire {pname}{comma}\n")),
                }
            }
            port_insert.push(')');
            edits.push(TextEdit {
                start: semi_start,
                end: semi_start,
                replacement: port_insert,
            });
        }
    }

    // 2. Declare parent tap wires right after the module header `;` (before instantiations).
    for conn in &mod_edit.child_connections {
        if let Some((wname, width)) = &conn.data_tap {
            body_prefix_decls.push_str(&format!("\n    wire [{width}-1:0] {wname};"));
        }
        if let Some(wname) = &conn.clk_tap {
            body_prefix_decls.push_str(&format!("\n    wire {wname};"));
        }
        if let Some(wname) = &conn.rst_tap {
            body_prefix_decls.push_str(&format!("\n    wire {wname};"));
        }
    }
    if !body_prefix_decls.is_empty() {
        body_prefix_decls.push('\n');
        edits.push(TextEdit {
            start: body_start,
            end: body_start,
            replacement: body_prefix_decls,
        });
    }

    // 3. Rewrite child instantiations inside this module (connecting taps, renaming clones / direct-binds,
    // splitting multi-instance statements if needed, and converting positional ports to named).
    if !mod_edit.child_connections.is_empty() {
        let find_conn_for_instance =
            |inst: &ast::Instance| -> Option<(usize, &ChildConnectionPlan)> {
                let name_tok = inst.name()?;
                let name = clean_ident(&name_tok);
                let name_range = name_tok.text_range();
                let inst_range = inst.syntax().text_range();
                mod_edit
                    .child_connections
                    .iter()
                    .enumerate()
                    .find(|(_, conn)| {
                        conn.inst_file_idx == mod_edit.file_idx
                            && conn.inst_name == name
                            && (name_range == conn.inst_name_range
                                || inst_range.contains_range(conn.inst_name_range)
                                || conn.inst_name_range.contains_range(name_range))
                    })
            };

        let mut handled_conns: HashSet<usize> = HashSet::new();
        let mut instantiations = Vec::new();
        collect_instantiations_in_node(module.syntax(), &mut instantiations);

        for inst_stmt in instantiations {
            let instances: Vec<ast::Instance> = inst_stmt.instances().collect();
            let matched_here: Vec<(usize, usize, &ChildConnectionPlan)> = instances
                .iter()
                .enumerate()
                .filter_map(|(i, inst)| {
                    find_conn_for_instance(inst).map(|(conn_idx, c)| (i, conn_idx, c))
                })
                .collect();
            if matched_here.is_empty() {
                continue;
            }

            let stmt_range = inst_stmt.syntax().text_range();
            let stmt_start: usize = stmt_range.start().into();
            let stmt_end: usize = stmt_range.end().into();
            let stmt_leading_ws = leading_trivia_len(&file.text[stmt_start..stmt_end]);
            let stmt_content_start = stmt_start + stmt_leading_ws;

            let needs_split = instances.len() > 1
                && matched_here
                    .iter()
                    .any(|(_, _, c)| c.target_module != c.orig_module || c.strip_params);

            if needs_split {
                // Split multi-instance statement `mod #(...) u0(...), u1(...);` into separate statements.
                let indent = line_indent_at(&file.text, stmt_content_start);
                let orig_header = extract_inst_header(&file.text, &inst_stmt, None, false)?;
                let mut rebuilt = String::new();
                for (i, inst) in instances.iter().enumerate() {
                    if i > 0 {
                        rebuilt.push('\n');
                        rebuilt.push_str(indent);
                    }
                    if let Some((_, conn_idx, conn)) =
                        matched_here.iter().find(|(idx, _, _)| *idx == i).copied()
                    {
                        let hdr = extract_inst_header(
                            &file.text,
                            &inst_stmt,
                            Some(&conn.target_module),
                            conn.strip_params,
                        )?;
                        let inst_text = rewrite_instance_text(&file.text, inst, conn, false)?;
                        rebuilt.push_str(&hdr);
                        rebuilt.push(' ');
                        rebuilt.push_str(&inst_text);
                        rebuilt.push(';');
                        handled_conns.insert(conn_idx);
                    } else {
                        let r = inst.syntax().text_range();
                        let s: usize = r.start().into();
                        let e: usize = r.end().into();
                        rebuilt.push_str(&orig_header);
                        rebuilt.push(' ');
                        rebuilt.push_str(file.text[s..e].trim());
                        rebuilt.push(';');
                    }
                }
                edits.push(TextEdit {
                    start: stmt_content_start,
                    end: stmt_end,
                    replacement: rebuilt,
                });
            } else if instances.len() == 1
                && let Some((_, conn_idx, conn)) = matched_here.first().copied()
                && (conn.target_module != conn.orig_module || conn.strip_params)
            {
                let hdr = extract_inst_header(
                    &file.text,
                    &inst_stmt,
                    Some(&conn.target_module),
                    conn.strip_params,
                )?;
                let inst_text = rewrite_instance_text(&file.text, &instances[0], conn, false)?;
                edits.push(TextEdit {
                    start: stmt_content_start,
                    end: stmt_end,
                    replacement: format!("{hdr} {inst_text};"),
                });
                handled_conns.insert(conn_idx);
            } else {
                // In-place per-instance ArgList edit (no module type change).
                for (i, conn_idx, conn) in matched_here {
                    let inst = &instances[i];
                    let r = inst.syntax().text_range();
                    let s: usize = r.start().into();
                    let e: usize = r.end().into();
                    let inst_text = rewrite_instance_text(&file.text, inst, conn, true)?;
                    edits.push(TextEdit {
                        start: s,
                        end: e,
                        replacement: inst_text,
                    });
                    handled_conns.insert(conn_idx);
                }
            }
        }

        for (conn_idx, conn) in mod_edit.child_connections.iter().enumerate() {
            if !handled_conns.contains(&conn_idx) {
                return Err(format!(
                    "could not locate CST instantiation `{}` inside module `{}`",
                    conn.scoped_inst_path, mod_edit.orig_module
                ));
            }
        }
    }

    // 4. Insert continuous assigns (for child tap ports) and/or top-level debugger glue before `endmodule`.
    let mut before_endmod = String::new();
    if let Some(concat_expr) = &mod_edit.data_concat_expr {
        before_endmod.push_str(&format!("    assign __alchitry_dbg_tap = {concat_expr};\n"));
    }
    if let Some(clk_expr) = &mod_edit.clk_expr {
        before_endmod.push_str(&format!("    assign __alchitry_dbg_clk = {clk_expr};\n"));
    }
    if let Some(rst_expr) = &mod_edit.rst_expr {
        before_endmod.push_str(&format!("    assign __alchitry_dbg_rst = {rst_expr};\n"));
    }
    if let Some(glue) = top_glue {
        before_endmod.push_str(glue);
    }
    if !before_endmod.is_empty() {
        edits.push(TextEdit {
            start: endmod_start,
            end: endmod_start,
            replacement: before_endmod,
        });
    }

    Ok(edits)
}

fn is_non_ansi_port_list(module: &ast::ModuleDecl, ports: &[ast::Port]) -> bool {
    if ports.is_empty() {
        return false;
    }
    // In ANSI headers, at least one port carries a direction keyword or data type;
    // in non-ANSI headers, ports are bare names and directions are declared as `PortDecl` items in the body.
    let any_ansi = ports.iter().any(|p| {
        p.data_type().is_some()
            || p.syntax().children_with_tokens().any(|el| {
                el.into_token().is_some_and(|tok| {
                    matches!(
                        tok.kind(),
                        SyntaxKind::INPUT_KW
                            | SyntaxKind::OUTPUT_KW
                            | SyntaxKind::INOUT_KW
                            | SyntaxKind::REF_KW
                    )
                })
            })
    });
    if any_ansi {
        return false;
    }
    module
        .items()
        .any(|item| matches!(item, ast::Item::PortDecl(_)))
        || !any_ansi
}

fn collect_instantiations_in_node(node: &SyntaxNode, out: &mut Vec<ast::Instantiation>) {
    for child in node.children() {
        if let Some(inst) = ast::Instantiation::cast(child.clone()) {
            out.push(inst);
        } else if !ast::ModuleDecl::can_cast(child.kind()) {
            collect_instantiations_in_node(&child, out);
        }
    }
}

fn line_indent_at(text: &str, offset: usize) -> &str {
    let line_start = text[..offset].rfind('\n').map_or(0, |idx| idx + 1);
    let prefix = &text[line_start..offset];
    let ws_len = prefix.len() - prefix.trim_start_matches([' ', '\t']).len();
    &prefix[..ws_len]
}

fn extract_inst_header(
    text: &str,
    inst_stmt: &ast::Instantiation,
    new_module_name: Option<&str>,
    strip_params: bool,
) -> Result<String, String> {
    let type_ref = inst_stmt
        .type_ref()
        .ok_or_else(|| "instantiation missing module type".to_owned())?;
    let tr_range = type_ref.syntax().text_range();
    let tr_start: usize = tr_range.start().into();
    let tr_end: usize = tr_range.end().into();
    let mut header = new_module_name
        .map(str::to_owned)
        .unwrap_or_else(|| text[tr_start..tr_end].trim().to_owned());

    if !strip_params && let Some(param_args) = inst_stmt.arg_list() {
        let hash_start = inst_stmt
            .hash_token()
            .map(|t| usize::from(t.text_range().start()))
            .unwrap_or_else(|| usize::from(param_args.syntax().text_range().start()));
        let param_end: usize = param_args.syntax().text_range().end().into();
        header.push(' ');
        header.push_str(text[hash_start..param_end].trim());
    }
    Ok(header)
}

fn leading_trivia_len(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i..].starts_with(b"//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i..].starts_with(b"/*") {
            i += 2;
            while i + 1 < bytes.len() && !bytes[i..].starts_with(b"*/") {
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            }
        } else {
            break;
        }
    }
    i
}

fn rewrite_instance_text(
    text: &str,
    inst: &ast::Instance,
    conn: &ChildConnectionPlan,
    preserve_leading_trivia: bool,
) -> Result<String, String> {
    let inst_range = inst.syntax().text_range();
    let inst_start: usize = inst_range.start().into();
    let inst_end: usize = inst_range.end().into();
    let raw_inst = &text[inst_start..inst_end];
    let leading = if preserve_leading_trivia {
        &raw_inst[..leading_trivia_len(raw_inst)]
    } else {
        ""
    };

    let arg_list = inst
        .arg_list()
        .ok_or_else(|| format!("instance `{}` missing port list `(...)`", conn.inst_name))?;
    let l_paren = arg_list
        .l_paren_token()
        .ok_or_else(|| format!("instance `{}` missing `(`", conn.inst_name))?;
    let r_paren = arg_list
        .r_paren_token()
        .ok_or_else(|| format!("instance `{}` missing `)`", conn.inst_name))?;

    let lp_end: usize = l_paren.text_range().end().into();
    let rp_start: usize = r_paren.text_range().start().into();

    let mut extra_conns = Vec::new();
    if let Some((wname, _)) = &conn.data_tap {
        extra_conns.push(format!(".__alchitry_dbg_tap({wname})"));
    }
    if let Some(wname) = &conn.clk_tap {
        extra_conns.push(format!(".__alchitry_dbg_clk({wname})"));
    }
    if let Some(wname) = &conn.rst_tap {
        extra_conns.push(format!(".__alchitry_dbg_rst({wname})"));
    }
    if extra_conns.is_empty() {
        return Ok(format!("{leading}{}", raw_inst.trim()));
    }

    let args: Vec<ast::Arg> = arg_list.args().collect();
    let has_named_or_wildcard = args.iter().any(|a| a.dot_token().is_some());
    let inner_trimmed = text[lp_end..rp_start].trim();

    if !inner_trimmed.is_empty() && !has_named_or_wildcard {
        // Positional port connection list: SV forbids mixing positional and named connections!
        // Convert positional slots (including empty `, ,` slots) into named connections using
        // `astli`'s resolved child port order before appending our synthetic tap port(s).
        let positional_slots = split_positional_arg_slots(text, &arg_list);
        if positional_slots.len() > conn.child_port_names.len() {
            return Err(format!(
                "positional instantiation `{}` has {} arguments but child module `{}` only has {} ports",
                conn.inst_name,
                positional_slots.len(),
                conn.target_module,
                conn.child_port_names.len()
            ));
        }
        let mut named_parts: Vec<String> = Vec::new();
        for (slot_idx, slot_expr) in positional_slots.into_iter().enumerate() {
            let port_name = &conn.child_port_names[slot_idx];
            if slot_expr.is_empty() {
                named_parts.push(format!(".{port_name}()"));
            } else {
                named_parts.push(format!(".{port_name}({slot_expr})"));
            }
        }
        named_parts.extend(extra_conns);

        let prefix = &text[inst_start..lp_end];
        let suffix = &text[rp_start..inst_end];
        return Ok(format!(
            "{leading}{}\n        {}\n    {}",
            prefix.trim_start(),
            named_parts.join(",\n        "),
            suffix.trim_end()
        ));
    }

    // Named / implicit / `.*` / empty connection list: append right before `)`.
    let addition = if inner_trimmed.is_empty() {
        format!("\n        {}\n    ", extra_conns.join(",\n        "))
    } else {
        format!(",\n        {}\n    ", extra_conns.join(",\n        "))
    };
    let rel_rp = rp_start - inst_start;
    let body_start = leading_trivia_len(raw_inst);
    let mut out = String::with_capacity(raw_inst.len() + addition.len());
    out.push_str(leading);
    out.push_str(&raw_inst[body_start..rel_rp]);
    out.push_str(&addition);
    out.push_str(raw_inst[rel_rp..].trim_end());
    Ok(out)
}

/// Splits a positional `ArgList` into trimmed expression strings, preserving empty
/// comma-separated slots (e.g. `(a, , c)` -> `["a", "", "c"]`).
fn split_positional_arg_slots(text: &str, arg_list: &ast::ArgList) -> Vec<String> {
    let mut slots = Vec::new();
    let Some(lp) = arg_list.l_paren_token() else {
        return slots;
    };
    let Some(rp) = arg_list.r_paren_token() else {
        return slots;
    };
    let mut cur_start: usize = lp.text_range().end().into();
    let end: usize = rp.text_range().start().into();
    for el in arg_list.syntax().children_with_tokens() {
        if let Some(tok) = el.into_token()
            && tok.kind() == SyntaxKind::COMMA
        {
            let comma_start: usize = tok.text_range().start().into();
            slots.push(text[cur_start..comma_start].trim().to_owned());
            cur_start = tok.text_range().end().into();
        }
    }
    slots.push(text[cur_start..end].trim().to_owned());
    slots
}

fn clean_ident(token: &SyntaxToken) -> String {
    let text = token.text().trim();
    text.strip_prefix('\\').unwrap_or(text).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SvOptions, analyze};

    fn dummy_glue(ctx: &SvTopGlueContext<'_>) -> Result<String, String> {
        Ok(format!(
            "\n    wire __dbg_clk = {};\n    wire __dbg_rst = {};\n    wire [31:0] __dbg_bus = {};\n",
            ctx.clk_sv, ctx.rst_sv, ctx.bus_expr
        ))
    }

    fn assert_sv_clean(files: &[StagedSvFile]) {
        let sources: Vec<SvSource> = files
            .iter()
            .enumerate()
            .map(|(i, f)| SvSource {
                file: alchitry_diagnostics::FileId(i as u32 + 1),
                path: PathBuf::from(&f.staged_name),
                text: f.text.clone(),
            })
            .collect();
        let analysis = analyze(
            &sources,
            &[],
            &SvOptions {
                lint: false,
                ..SvOptions::default()
            },
        );
        let errors: Vec<_> = analysis
            .diagnostics
            .iter()
            .filter(|d| d.severity == alchitry_diagnostics::Severity::Error)
            .collect();
        assert!(
            errors.is_empty(),
            "instrumented SV had analysis errors: {errors:#?}\nFiles:\n{}",
            files
                .iter()
                .map(|f| format!("=== {} ===\n{}", f.staged_name, f.text))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    #[test]
    fn clones_parameterized_sv_module_on_width_conflict_and_rewrites_endmodule_label() {
        let mut files = vec![
            StagedSvFile {
                staged_name: "1_fifo.sv".into(),
                path: PathBuf::from("source/fifo.sv"),
                text: r#"
module fifo #(parameter int WIDTH = 8) (
    input logic clk,
    input logic [WIDTH-1:0] din,
    output logic [WIDTH-1:0] dout
);
    logic [WIDTH-1:0] head;
    always_ff @(posedge clk) head <= din;
    assign dout = head;
endmodule : fifo
"#
                .to_owned(),
            },
            StagedSvFile {
                staged_name: "2_top.sv".into(),
                path: PathBuf::from("source/top.sv"),
                text: r#"
module top (
    input logic clk,
    input logic [7:0] rx_in,
    input logic [15:0] tx_in,
    output logic [7:0] rx_out,
    output logic [15:0] tx_out
);
    fifo #(.WIDTH(8)) u_rx (.clk(clk), .din(rx_in), .dout(rx_out));
    fifo #(.WIDTH(16)) u_tx (.clk(clk), .din(tx_in), .dout(tx_out));
endmodule
"#
                .to_owned(),
            },
        ];

        let spec = SvInstrumentPlanSpec {
            top_module: "top".into(),
            clock_path: "clk".into(),
            reset_path: None,
            signals: vec![
                SvTapRequest {
                    path: "u_rx.head".into(),
                    explicit_width: None,
                },
                SvTapRequest {
                    path: "u_tx.head".into(),
                    explicit_width: None,
                },
            ],
        };

        let plan = plan_sv_instrumentation(&files, &[], &spec, &|_, _| None).unwrap();
        assert_eq!(plan.resolved_signals[0].width, 8);
        assert_eq!(plan.resolved_signals[1].width, 16);

        apply_sv_instrumentation(&mut files, &plan, &dummy_glue).unwrap();
        assert!(files[0].text.contains("module fifo__alchitry_dbg_0"));
        assert!(files[0].text.contains("endmodule : fifo__alchitry_dbg_0"));
        assert!(
            files[1]
                .text
                .contains("fifo__alchitry_dbg_0 #(.WIDTH(16)) u_tx")
        );
        assert_sv_clean(&files);
    }

    #[test]
    fn handles_non_ansi_positional_multi_module_and_dedicated_child_clock_bubbling() {
        let mut files = vec![StagedSvFile {
            staged_name: "1_all.sv".into(),
            path: PathBuf::from("source/all.sv"),
            text: r#"
module clk_gen (clk_in, unused_p, clk_div);
    input clk_in;
    input unused_p;
    output clk_div;
    reg internal_clk;
    always @(posedge clk_in) internal_clk <= ~internal_clk;
    assign clk_div = internal_clk;
endmodule

module top (
    input wire ref_clk,
    output wire led
);
    wire slow_clk;
    clk_gen u_gen (ref_clk, , slow_clk);
    assign led = slow_clk;
endmodule

module helper_after_top (input wire a, output wire b);
    assign b = a;
endmodule
"#
            .to_owned(),
        }];

        let spec = SvInstrumentPlanSpec {
            top_module: "top".into(),
            clock_path: "u_gen.internal_clk".into(),
            reset_path: None,
            signals: vec![SvTapRequest {
                path: "led".into(),
                explicit_width: None,
            }],
        };

        let plan = plan_sv_instrumentation(&files, &[], &spec, &|_, _| None).unwrap();
        apply_sv_instrumentation(&mut files, &plan, &dummy_glue).unwrap();

        let txt = &files[0].text;
        // Dedicated 1-bit clock port on non-ANSI module (NOT packed into __alchitry_dbg_tap!)
        assert!(txt.contains("output wire __alchitry_dbg_clk;"), "{txt}");
        assert!(!txt.contains("__alchitry_dbg_tap"), "{txt}");
        // Positional connection `(ref_clk, , slow_clk)` converted to named including empty `.unused_p()`
        assert!(txt.contains(".clk_in(ref_clk)"), "{txt}");
        assert!(txt.contains(".unused_p()"), "{txt}");
        assert!(txt.contains(".clk_div(slow_clk)"), "{txt}");
        assert!(
            txt.contains(".__alchitry_dbg_clk(__alchitry_dbg_clk_u_gen)"),
            "{txt}"
        );
        // Glue injected inside `top`, NOT inside `helper_after_top`
        let glue_pos = txt.find("__dbg_clk").unwrap();
        let helper_pos = txt.find("module helper_after_top").unwrap();
        assert!(glue_pos < helper_pos, "{txt}");
        assert_sv_clean(&files);
    }

    #[test]
    fn handles_four_level_sv_lucid_sv_lucid_nesting_with_monomorphized_wrapper() {
        let mut files = vec![
            StagedSvFile {
                staged_name: "lucid_leaf__SIZE_10.sv".into(),
                path: PathBuf::from("lucid_leaf__SIZE_10.sv"),
                text: r#"
module lucid_leaf__SIZE_10 (
    input logic clk,
    output logic [9:0] out
);
    logic [9:0] D_cnt_q;
    assign out = D_cnt_q;
endmodule
"#
                .to_owned(),
            },
            StagedSvFile {
                staged_name: "lucid_leaf.sv".into(),
                path: PathBuf::from("lucid_leaf.sv"),
                text: r#"
module lucid_leaf #(parameter SIZE = 8) (
    input logic clk,
    output logic [SIZE-1:0] out
);
    generate
        if (SIZE == 10) begin : gen_m0
            lucid_leaf__SIZE_10 u_mono (.clk(clk), .out(out));
        end
    endgenerate
endmodule
"#
                .to_owned(),
            },
            StagedSvFile {
                staged_name: "1_sv_mid.sv".into(),
                path: PathBuf::from("source/sv_mid.sv"),
                text: r#"
module sv_mid #(parameter int W = 8) (
    input logic clk,
    output logic [W-1:0] y
);
    logic [W-1:0] mid_sig;
    lucid_leaf #(.SIZE(W)) u_leaf (.clk(clk), .out(mid_sig));
    assign y = mid_sig;
endmodule
"#
                .to_owned(),
            },
            StagedSvFile {
                staged_name: "lucid_outer.sv".into(),
                path: PathBuf::from("lucid_outer.sv"),
                text: r#"
module lucid_outer (
    input logic clk,
    output logic [9:0] z
);
    sv_mid #(.W(10)) u_sv_mid (.clk(clk), .y(z));
endmodule
"#
                .to_owned(),
            },
            StagedSvFile {
                staged_name: "2_sv_top.sv".into(),
                path: PathBuf::from("source/sv_top.sv"),
                text: r#"
module sv_top (
    input logic clk,
    output logic [9:0] led
);
    lucid_outer u_outer (.clk(clk), .z(led));
endmodule
"#
                .to_owned(),
            },
        ];

        let spec = SvInstrumentPlanSpec {
            top_module: "sv_top".into(),
            clock_path: "clk".into(),
            reset_path: None,
            signals: vec![
                SvTapRequest {
                    path: "u_outer.u_sv_mid.u_leaf.cnt.q".into(),
                    explicit_width: None,
                },
                SvTapRequest {
                    path: "u_outer.u_sv_mid.mid_sig".into(),
                    explicit_width: None,
                },
            ],
        };

        let resolver = |sv_mod: &str, local: &str| -> Option<String> {
            if sv_mod == "lucid_leaf__SIZE_10" && local == "cnt.q" {
                Some("D_cnt_q".to_owned())
            } else {
                None
            }
        };

        let plan = plan_sv_instrumentation(&files, &[], &spec, &resolver).unwrap();
        assert_eq!(plan.resolved_signals[0].width, 10);
        assert_eq!(plan.resolved_signals[1].width, 10);

        apply_sv_instrumentation(&mut files, &plan, &dummy_glue).unwrap();
        // Direct-bound SV -> monomorphized Lucid wrapper to concrete specialization!
        assert!(
            files[2].text.contains("lucid_leaf__SIZE_10 u_leaf"),
            "expected direct bind in sv_mid:\n{}",
            files[2].text
        );
        assert_sv_clean(&files);
    }

    #[test]
    fn rejects_unpacked_array_and_missing_signal_with_clear_error() {
        let files = vec![StagedSvFile {
            staged_name: "1_top.sv".into(),
            path: PathBuf::from("source/top.sv"),
            text: r#"
module top (input logic clk);
    logic [7:0] mem [0:3];
endmodule
"#
            .to_owned(),
        }];

        let bad_arr = SvInstrumentPlanSpec {
            top_module: "top".into(),
            clock_path: "clk".into(),
            reset_path: None,
            signals: vec![SvTapRequest {
                path: "mem".into(),
                explicit_width: None,
            }],
        };
        let err = plan_sv_instrumentation(&files, &[], &bad_arr, &|_, _| None).unwrap_err();
        assert!(err.contains("unpacked array"), "{err}");

        // Individual element `mem[0]` IS allowed and resolves to 8 bits!
        let ok_elem = SvInstrumentPlanSpec {
            top_module: "top".into(),
            clock_path: "clk".into(),
            reset_path: None,
            signals: vec![SvTapRequest {
                path: "mem[0]".into(),
                explicit_width: None,
            }],
        };
        let plan = plan_sv_instrumentation(&files, &[], &ok_elem, &|_, _| None).unwrap();
        assert_eq!(plan.resolved_signals[0].width, 8);
    }

    #[test]
    fn generate_if_else_and_active_sibling_blocks_do_not_collide_or_touch_inactive_branch() {
        let mut files = vec![
            StagedSvFile {
                staged_name: "1_subs.sv".into(),
                path: PathBuf::from("source/subs.sv"),
                text: r#"
module sub_fast (input logic clk, output logic [7:0] y);
    logic [7:0] fast_reg;
    always_ff @(posedge clk) fast_reg <= fast_reg + 1'b1;
    assign y = fast_reg;
endmodule

module sub_slow (input logic clk, output logic [3:0] y);
    logic [3:0] slow_reg;
    always_ff @(posedge clk) slow_reg <= slow_reg + 1'b1;
    assign y = slow_reg;
endmodule
"#
                .to_owned(),
            },
            StagedSvFile {
                staged_name: "2_top.sv".into(),
                path: PathBuf::from("source/top.sv"),
                text: r#"
module top #(parameter bit USE_FAST = 1) (input logic clk, output logic [7:0] led);
    logic [7:0] y_a;
    logic [3:0] y_b;
    if (USE_FAST) begin : g_sel
        sub_fast u_leaf (.clk(clk), .y(y_a));
    end else begin : g_sel
        sub_slow u_leaf (.clk(clk), .y(y_b));
    end
    if (1) begin : g_other
        sub_slow u_leaf (.clk(clk), .y(y_b));
    end
    assign led = y_a ^ {4'b0, y_b};
endmodule
"#
                .to_owned(),
            },
        ];

        let spec = SvInstrumentPlanSpec {
            top_module: "top".into(),
            clock_path: "clk".into(),
            reset_path: None,
            signals: vec![
                SvTapRequest {
                    path: "g_sel.u_leaf.fast_reg".into(),
                    explicit_width: None,
                },
                SvTapRequest {
                    path: "g_other.u_leaf.slow_reg".into(),
                    explicit_width: None,
                },
            ],
        };

        let plan = plan_sv_instrumentation(&files, &[], &spec, &|_, _| None).unwrap();
        assert_eq!(plan.resolved_signals[0].width, 8);
        assert_eq!(plan.resolved_signals[1].width, 4);

        apply_sv_instrumentation(&mut files, &plan, &dummy_glue).unwrap();
        let top_text = &files[1].text;
        // Distinct scoped wires for both active `u_leaf` instances.
        assert!(
            top_text.contains("__alchitry_dbg_tap_g_sel_u_leaf"),
            "{top_text}"
        );
        assert!(
            top_text.contains("__alchitry_dbg_tap_g_other_u_leaf"),
            "{top_text}"
        );
        // Inactive `else` branch `sub_slow u_leaf (.clk(clk), .y(y_b));` MUST remain untouched!
        let else_pos = top_text.find("else begin").unwrap();
        let other_pos = top_text.find("if (1) begin : g_other").unwrap();
        let inactive_branch = &top_text[else_pos..other_pos];
        assert!(
            !inactive_branch.contains("__alchitry_dbg_tap"),
            "inactive else branch must not be rewritten:\n{inactive_branch}"
        );
        assert_sv_clean(&files);
    }

    #[test]
    fn rejects_native_sv_module_inside_generate_for_loop() {
        let files = vec![
            StagedSvFile {
                staged_name: "1_lane.sv".into(),
                path: PathBuf::from("source/lane.sv"),
                text: r#"
module lane (input logic clk, output logic [3:0] y);
    logic [3:0] acc;
    always_ff @(posedge clk) acc <= acc + 1'b1;
    assign y = acc;
endmodule
"#
                .to_owned(),
            },
            StagedSvFile {
                staged_name: "2_top.sv".into(),
                path: PathBuf::from("source/top.sv"),
                text: r#"
module top (input logic clk, output logic [3:0] y0, output logic [3:0] y1);
    logic [3:0] ys [0:1];
    for (genvar i = 0; i < 2; i++) begin : g_lane
        lane u_lane (.clk(clk), .y(ys[i]));
    end
    assign y0 = ys[0];
    assign y1 = ys[1];
endmodule
"#
                .to_owned(),
            },
        ];

        let spec = SvInstrumentPlanSpec {
            top_module: "top".into(),
            clock_path: "clk".into(),
            reset_path: None,
            signals: vec![SvTapRequest {
                path: "g_lane[0].u_lane.acc".into(),
                explicit_width: None,
            }],
        };

        let err = plan_sv_instrumentation(&files, &[], &spec, &|_, _| None).unwrap_err();
        assert!(err.contains("generate for"), "{err}");
    }

    #[test]
    fn resolves_subdirectory_relative_include_headers_during_planning() {
        let files = vec![StagedSvFile {
            staged_name: "1_top.sv".into(),
            path: PathBuf::from("source/top.sv"),
            text: r#"`include "inc/defs.svh"
module top (
    input  logic              clk,
    output logic [`BUS_W-1:0] led
);
    assign led = '0;
endmodule
"#
            .to_owned(),
        }];
        let headers = vec![SvSource {
            file: alchitry_diagnostics::FileId(10),
            path: PathBuf::from("source/inc/defs.svh"),
            text: "`define BUS_W 12\n".to_owned(),
        }];
        let spec = SvInstrumentPlanSpec {
            top_module: "top".into(),
            clock_path: "clk".into(),
            reset_path: None,
            signals: vec![SvTapRequest {
                path: "led".into(),
                explicit_width: None,
            }],
        };
        let plan = plan_sv_instrumentation(&files, &headers, &spec, &|_, _| None).unwrap();
        assert_eq!(plan.resolved_signals[0].width, 12);
    }

    #[test]
    fn clones_tapped_module_when_sibling_instance_uses_wildcard_port_connections() {
        let mut files = vec![
            StagedSvFile {
                staged_name: "1_sub.sv".into(),
                path: PathBuf::from("source/sub.sv"),
                text: r#"
module sub (input logic clk, output logic [3:0] y);
    logic [3:0] inner;
    always_ff @(posedge clk) inner <= inner + 1'b1;
    assign y = inner;
endmodule
"#
                .to_owned(),
            },
            StagedSvFile {
                staged_name: "2_top.sv".into(),
                path: PathBuf::from("source/top.sv"),
                text: r#"
module top (input logic clk, output logic [3:0] led);
    logic [3:0] y;
    logic [3:0] y_tapped;
    sub u_wild (.*);
    sub u_tap (.clk(clk), .y(y_tapped));
    assign led = y ^ y_tapped;
endmodule
"#
                .to_owned(),
            },
        ];

        let spec = SvInstrumentPlanSpec {
            top_module: "top".into(),
            clock_path: "clk".into(),
            reset_path: None,
            signals: vec![SvTapRequest {
                path: "u_tap.inner".into(),
                explicit_width: None,
            }],
        };
        let plan = plan_sv_instrumentation(&files, &[], &spec, &|_, _| None).unwrap();
        apply_sv_instrumentation(&mut files, &plan, &dummy_glue).unwrap();
        assert!(
            files[0].text.contains("module sub__alchitry_dbg_0"),
            "expected clone to keep original `sub` clean for `.*` sibling:\n{}",
            files[0].text
        );
        assert!(
            files[1].text.contains("sub__alchitry_dbg_0 u_tap"),
            "{}",
            files[1].text
        );
        assert_sv_clean(&files);
    }
}
