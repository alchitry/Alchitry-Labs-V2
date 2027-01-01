use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use astli::{
    parse::SyntaxTree,
    syntax::{
        SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken,
        ast::{self, AstNode},
        tokenize,
    },
};
use text_size::{TextRange, TextSize};

use crate::{SvElaborationSession, SvSource};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvModuleSummary {
    pub name: String,
    pub name_range: TextRange,
    pub instances: Vec<SvInstanceSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvInstanceSummary {
    pub module_name: String,
    pub instance_name: String,
    pub array_dims: Vec<String>,
    pub range: TextRange,
}

/// Bit/array/struct shape extracted from SystemVerilog elaboration for timing source mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SvTimingShape {
    Bits { width: u32 },
    Array { len: u32, elem: Box<SvTimingShape> },
    Struct { fields: Vec<SvTimingStructField> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvTimingStructField {
    pub name: String,
    pub shape: SvTimingShape,
}

impl SvTimingShape {
    pub fn bit_width(&self) -> Option<u32> {
        match self {
            Self::Bits { width } => Some(*width),
            Self::Array { len, elem } => elem.bit_width()?.checked_mul(*len),
            Self::Struct { fields } => fields.iter().try_fold(0u32, |total, field| {
                total.checked_add(field.shape.bit_width()?)
            }),
        }
    }
}

/// Signal or port recorded for a SystemVerilog module in the unified build timing map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvTimingSignal {
    pub name: String,
    pub kind: String,
    pub start: u32,
    pub end: u32,
    pub dims: Vec<u32>,
    pub shape: Option<SvTimingShape>,
    pub signed: bool,
}

/// Child instantiation recorded for a SystemVerilog module in the unified build timing map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvTimingInstance {
    /// Instance name, prefixed by enclosing named `generate` block labels (e.g. `gen_lane.u_sub`).
    pub instance_name: String,
    pub module_name: String,
    pub array_dims: usize,
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvCdcEndpointKind {
    Register,
    Port,
    Instance,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvCdcEndpoint {
    pub name: String,
    pub kind: SvCdcEndpointKind,
    pub indices: Vec<u32>,
}

/// Scoped CDC/timing constraint extracted from SystemVerilog `(* ... *)` attributes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SvCdcConstraint {
    AsyncReg {
        endpoint: SvCdcEndpoint,
    },
    CdcMaxDelay {
        from: SvCdcEndpoint,
        to: SvCdcEndpoint,
        max_ps: Option<u64>,
    },
    FalsePath {
        from: SvCdcEndpoint,
        to: SvCdcEndpoint,
    },
    FalsePathEndpoint {
        endpoint: SvCdcEndpoint,
    },
}

/// Complete timing source-map and CDC metadata for one SystemVerilog module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvModuleTimingInfo {
    pub name: String,
    pub file: PathBuf,
    pub signals: Vec<SvTimingSignal>,
    pub instances: Vec<SvTimingInstance>,
    pub timing_constraints: Vec<SvCdcConstraint>,
}

pub fn extract_module_summaries(path: &Path, text: &str) -> Vec<SvModuleSummary> {
    let tree = SyntaxTree::parse(path.to_owned(), text.to_owned());
    let Some(file) = ast::SourceFile::cast(tree.root().clone()) else {
        return Vec::new();
    };
    let mut modules = Vec::new();
    for item in file.items() {
        if let ast::Item::ModuleDecl(module) = item
            && let Some(summary) = extract_module_summary(&module)
        {
            modules.push(summary);
        }
    }
    modules
}

/// Computes a deterministic topological compilation order over Verilog/SystemVerilog sources:
///
/// 1. `lucid_globals.sv` (if present) always comes first.
/// 2. Files declaring `package <name>` are ordered before files referencing `<name>::` or
///    `import <name>::`, respecting transitive package-to-package dependency chains.
/// 3. Remaining SV/Verilog files follow in deterministic normalized path order.
/// 4. Cycles (if any) are broken deterministically without dropping files or looping.
pub fn order_sv_sources<T>(
    items: &[T],
    path_of: impl Fn(&T) -> &Path,
    text_of: impl Fn(&T) -> &str,
) -> Vec<usize> {
    let n = items.len();
    if n <= 1 {
        return (0..n).collect();
    }

    let mut defined_pkgs: Vec<HashSet<String>> = vec![HashSet::new(); n];
    let mut referenced_pkgs: Vec<HashSet<String>> = vec![HashSet::new(); n];
    let mut pkg_owners: HashMap<String, Vec<usize>> = HashMap::new();
    let mut sort_keys: Vec<(u8, String, usize)> = Vec::with_capacity(n);

    for (idx, item) in items.iter().enumerate() {
        let path = path_of(item);
        let text = text_of(item);
        let is_globals =
            path.file_name().and_then(|name| name.to_str()) == Some("lucid_globals.sv");

        let (defs, refs) = scan_package_deps(text);
        let has_pkg_def = !defs.is_empty();
        for pkg in &defs {
            pkg_owners.entry(pkg.clone()).or_default().push(idx);
        }
        defined_pkgs[idx] = defs;
        referenced_pkgs[idx] = refs;

        let tier = if is_globals {
            0u8
        } else if has_pkg_def {
            1u8
        } else {
            2u8
        };
        let norm_path = path.to_string_lossy().replace('\\', "/");
        sort_keys.push((tier, norm_path, idx));
    }

    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_degree: Vec<usize> = vec![0; n];
    let mut edge_seen: HashSet<(usize, usize)> = HashSet::new();

    for (consumer, refs) in referenced_pkgs.iter().enumerate() {
        for pkg in refs {
            if defined_pkgs[consumer].contains(pkg) {
                continue;
            }
            if let Some(owners) = pkg_owners.get(pkg) {
                for &owner in owners {
                    if owner != consumer && edge_seen.insert((owner, consumer)) {
                        adj[owner].push(consumer);
                        in_degree[consumer] += 1;
                    }
                }
            }
        }
    }

    // Ensure `lucid_globals.sv` (tier 0) precedes every other source file.
    let globals_indices: Vec<usize> = (0..n).filter(|&i| sort_keys[i].0 == 0).collect();
    for &g in &globals_indices {
        for dst in 0..n {
            if sort_keys[dst].0 > 0 && edge_seen.insert((g, dst)) {
                adj[g].push(dst);
                in_degree[dst] += 1;
            }
        }
    }

    let mut ready: BinaryHeap<Reverse<(u8, String, usize)>> = BinaryHeap::new();
    for i in 0..n {
        if in_degree[i] == 0 {
            ready.push(Reverse(sort_keys[i].clone()));
        }
    }

    let mut emitted = vec![false; n];
    let mut order = Vec::with_capacity(n);

    while order.len() < n {
        if let Some(Reverse((_, _, idx))) = ready.pop() {
            if emitted[idx] {
                continue;
            }
            emitted[idx] = true;
            order.push(idx);
            for &next in &adj[idx] {
                in_degree[next] = in_degree[next].saturating_sub(1);
                if in_degree[next] == 0 && !emitted[next] {
                    ready.push(Reverse(sort_keys[next].clone()));
                }
            }
        } else {
            // Break dependency cycles deterministically by choosing the smallest unemitted key.
            let Some(next_idx) = (0..n)
                .filter(|&i| !emitted[i])
                .min_by(|&a, &b| sort_keys[a].cmp(&sort_keys[b]))
            else {
                break;
            };
            emitted[next_idx] = true;
            order.push(next_idx);
            for &next in &adj[next_idx] {
                in_degree[next] = in_degree[next].saturating_sub(1);
                if in_degree[next] == 0 && !emitted[next] {
                    ready.push(Reverse(sort_keys[next].clone()));
                }
            }
        }
    }

    order
}

/// Convenience wrapper over [`order_sv_sources`] that reads staged `.sv`/`.v` files from disk
/// (treating unreadable paths as empty text so tests with virtual paths still sort deterministically).
pub fn order_sv_source_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let entries: Vec<(&PathBuf, String)> = paths
        .iter()
        .map(|path| (path, fs::read_to_string(path).unwrap_or_default()))
        .collect();
    let indices = order_sv_sources(&entries, |(p, _)| p.as_path(), |(_, t)| t.as_str());
    indices
        .into_iter()
        .map(|idx| entries[idx].0.clone())
        .collect()
}

/// Returns `true` when Verilog source text genuinely uses SystemVerilog-only syntax
/// (and therefore needs `-sv` in Vivado), while returning `false` for pure Verilog-2001
/// modules—including legacy Verilog that uses SV keywords such as `logic`, `bit`, `int`,
/// `type`, `do`, or `priority` as signal or port identifiers.
pub fn verilog_file_uses_sv_constructs(text: &str) -> bool {
    let sig: Vec<_> = tokenize(text)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();

    for (idx, tok) in sig.iter().enumerate() {
        let next = sig.get(idx + 1);
        let next_kind = next.map(|t| t.kind);
        let prev_kind = idx.checked_sub(1).map(|i| sig[i].kind);

        match tok.kind {
            // Unambiguous SV-only tokens / keywords that are not legal Verilog-2001 syntax.
            SyntaxKind::ALWAYS_COMB_KW
            | SyntaxKind::ALWAYS_FF_KW
            | SyntaxKind::ALWAYS_LATCH_KW
            | SyntaxKind::COLON_COLON
            | SyntaxKind::APOSTROPHE_L_BRACE
            | SyntaxKind::UNBASED_UNSIZED_LITERAL
            | SyntaxKind::PLUS_PLUS
            | SyntaxKind::MINUS_MINUS
            | SyntaxKind::PLUS_EQ
            | SyntaxKind::MINUS_EQ
            | SyntaxKind::STAR_EQ
            | SyntaxKind::SLASH_EQ
            | SyntaxKind::PERCENT_EQ
            | SyntaxKind::AMP_EQ
            | SyntaxKind::PIPE_EQ
            | SyntaxKind::CARET_EQ
            | SyntaxKind::LT_LT_EQ
            | SyntaxKind::LT_LT_LT_EQ
            | SyntaxKind::GT_GT_EQ
            | SyntaxKind::GT_GT_GT_EQ
            | SyntaxKind::EQ_EQ_QUESTION
            | SyntaxKind::BANG_EQ_QUESTION
            | SyntaxKind::MODPORT_KW
            | SyntaxKind::ENDINTERFACE_KW
            | SyntaxKind::ENDPACKAGE_KW
            | SyntaxKind::ENDCLASS_KW
            | SyntaxKind::ENDPROGRAM_KW
            | SyntaxKind::ENDCLOCKING_KW => return true,

            // `.*` implicit wildcard port connection.
            SyntaxKind::DOT
                if next.is_some_and(|n| n.kind == SyntaxKind::STAR && tok.end == n.start) =>
            {
                return true;
            }

            // SV data types: only treated as SV when followed by a declarator/type token,
            // NOT when used as a Verilog-2001 identifier (e.g. `wire logic;`, `input bit,`,
            // `assign y = logic[0];`, or `if (logic[0])`).
            SyntaxKind::LOGIC_KW
            | SyntaxKind::BIT_KW
            | SyntaxKind::BYTE_KW
            | SyntaxKind::SHORTINT_KW
            | SyntaxKind::INT_KW
            | SyntaxKind::LONGINT_KW => {
                if matches!(
                    next_kind,
                    Some(
                        SyntaxKind::IDENT
                            | SyntaxKind::ESCAPED_IDENT
                            | SyntaxKind::SIGNED_KW
                            | SyntaxKind::UNSIGNED_KW
                    )
                ) {
                    return true;
                }
                if next_kind == Some(SyntaxKind::L_BRACK) {
                    // Skip one or more balanced `[...]` packed dimensions (e.g. `logic [7:0] x`
                    // or `logic [3:0][7:0] x`) and verify a declarator/type token follows,
                    // rather than expression indexing such as `if (logic[0])` or `f(logic[0])`.
                    let mut j = idx + 1;
                    while j < sig.len() && sig[j].kind == SyntaxKind::L_BRACK {
                        let mut depth = 0usize;
                        while j < sig.len() {
                            match sig[j].kind {
                                SyntaxKind::L_BRACK => depth += 1,
                                SyntaxKind::R_BRACK => {
                                    depth -= 1;
                                    if depth == 0 {
                                        j += 1;
                                        break;
                                    }
                                }
                                _ => {}
                            }
                            j += 1;
                        }
                        if depth != 0 {
                            break;
                        }
                    }
                    if matches!(
                        sig.get(j).map(|t| t.kind),
                        Some(
                            SyntaxKind::IDENT
                                | SyntaxKind::ESCAPED_IDENT
                                | SyntaxKind::SIGNED_KW
                                | SyntaxKind::UNSIGNED_KW
                        )
                    ) {
                        return true;
                    }
                }
            }

            SyntaxKind::STRUCT_KW | SyntaxKind::UNION_KW | SyntaxKind::ENUM_KW => {
                if matches!(
                    next_kind,
                    Some(
                        SyntaxKind::L_BRACE
                            | SyntaxKind::PACKED_KW
                            | SyntaxKind::LOGIC_KW
                            | SyntaxKind::BIT_KW
                            | SyntaxKind::INT_KW
                            | SyntaxKind::INTEGER_KW
                            | SyntaxKind::SIGNED_KW
                            | SyntaxKind::UNSIGNED_KW
                    )
                ) {
                    return true;
                }
            }

            SyntaxKind::TYPEDEF_KW => {
                if matches!(
                    next_kind,
                    Some(
                        SyntaxKind::STRUCT_KW
                            | SyntaxKind::UNION_KW
                            | SyntaxKind::ENUM_KW
                            | SyntaxKind::LOGIC_KW
                            | SyntaxKind::BIT_KW
                            | SyntaxKind::BYTE_KW
                            | SyntaxKind::SHORTINT_KW
                            | SyntaxKind::INT_KW
                            | SyntaxKind::LONGINT_KW
                            | SyntaxKind::CLASS_KW
                            | SyntaxKind::INTERFACE_KW
                            | SyntaxKind::IDENT
                            | SyntaxKind::ESCAPED_IDENT
                    )
                ) {
                    return true;
                }
            }

            SyntaxKind::PACKAGE_KW
            | SyntaxKind::INTERFACE_KW
            | SyntaxKind::CLASS_KW
            | SyntaxKind::PROGRAM_KW => {
                if !matches!(
                    prev_kind,
                    Some(
                        SyntaxKind::WIRE_KW
                            | SyntaxKind::REG_KW
                            | SyntaxKind::INPUT_KW
                            | SyntaxKind::OUTPUT_KW
                            | SyntaxKind::INOUT_KW
                            | SyntaxKind::DOT
                    )
                ) && matches!(
                    next_kind,
                    Some(
                        SyntaxKind::IDENT
                            | SyntaxKind::ESCAPED_IDENT
                            | SyntaxKind::AUTOMATIC_KW
                            | SyntaxKind::STATIC_KW
                            | SyntaxKind::CLASS_KW
                    )
                ) {
                    return true;
                }
            }

            SyntaxKind::UNIQUE_KW | SyntaxKind::PRIORITY_KW => {
                if matches!(
                    next_kind,
                    Some(
                        SyntaxKind::IF_KW
                            | SyntaxKind::CASE_KW
                            | SyntaxKind::CASEZ_KW
                            | SyntaxKind::CASEX_KW
                    )
                ) {
                    return true;
                }
            }

            SyntaxKind::INSIDE_KW if next_kind == Some(SyntaxKind::L_BRACE) => {
                return true;
            }

            _ => {}
        }
    }

    false
}

/// Extracts timing source-map metadata (modules, signals with source spans and elaborated bit
/// shapes, instances with generate-block prefixes, and SV CDC attributes) for all SystemVerilog
/// source files.
pub fn extract_sv_timing_info(
    sources: &[SvSource],
    headers: &[SvSource],
    defines: &[(String, String)],
    include_dirs: &[PathBuf],
    extra_sources: &[SvSource],
) -> Vec<SvModuleTimingInfo> {
    if sources.is_empty() {
        return Vec::new();
    }

    let session = SvElaborationSession::new_with_config(
        sources,
        headers,
        &[],
        defines,
        include_dirs,
        extra_sources,
    );

    let mut modules = Vec::new();
    for src in sources {
        let tree = SyntaxTree::parse(src.path.clone(), src.text.clone());
        let Some(file) = ast::SourceFile::cast(tree.root().clone()) else {
            continue;
        };
        for item in file.items() {
            if let ast::Item::ModuleDecl(module) = item
                && let Some(mut info) = extract_module_timing_info(&module, &src.path)
            {
                if let Some(shapes) = session
                    .as_ref()
                    .map(|s| s.signal_shapes_and_signed_for_module(&info.name))
                {
                    for sig in &mut info.signals {
                        if let Some((dims, shape, signed)) = shapes.get(&sig.name) {
                            sig.dims = dims.clone();
                            sig.shape = Some(shape.clone());
                            sig.signed = *signed;
                        }
                    }
                }
                modules.push(info);
            }
        }
    }

    modules
}

fn scan_package_deps(text: &str) -> (HashSet<String>, HashSet<String>) {
    let mut defined = HashSet::new();
    let mut referenced = HashSet::new();
    let sig: Vec<_> = tokenize(text)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();

    for (idx, tok) in sig.iter().enumerate() {
        if tok.kind == SyntaxKind::PACKAGE_KW {
            let mut j = idx + 1;
            while let Some(next) = sig.get(j) {
                if matches!(next.kind, SyntaxKind::AUTOMATIC_KW | SyntaxKind::STATIC_KW) {
                    j += 1;
                    continue;
                }
                if matches!(next.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
                    let raw = next.text(text).trim();
                    let clean = raw.strip_prefix('\\').unwrap_or(raw);
                    if !clean.is_empty() {
                        defined.insert(clean.to_owned());
                    }
                }
                break;
            }
        } else if matches!(tok.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            && sig.get(idx + 1).map(|t| t.kind) == Some(SyntaxKind::COLON_COLON)
        {
            let raw = tok.text(text).trim();
            let clean = raw.strip_prefix('\\').unwrap_or(raw);
            if !clean.is_empty() && clean != "std" && clean != "$unit" {
                referenced.insert(clean.to_owned());
            }
        }
    }

    (defined, referenced)
}

fn extract_module_timing_info(module: &ast::ModuleDecl, file: &Path) -> Option<SvModuleTimingInfo> {
    let name_token = module.name()?;
    let module_name = clean_ident(&name_token);

    let mut signals = Vec::new();
    let mut signal_indices: HashMap<String, usize> = HashMap::new();
    let mut ports: HashSet<String> = HashSet::new();
    let mut regs: HashSet<String> = HashSet::new();
    let mut instance_names: HashSet<String> = HashSet::new();
    let mut instances = Vec::new();
    let mut raw_constraints: Vec<RawCdcAttr> = Vec::new();

    // 1. Module-level attributes (`(* alchitry_cdc_max_delay = "..." *)`, `(* alchitry_false_path = "..." *)`).
    collect_node_cdc_attrs(
        module.syntax(),
        AttrTarget::Module,
        &[],
        &mut raw_constraints,
    );

    // 2. Port header (`module m (input logic clk, ...)`).
    if let Some(port_list) = module.port_list() {
        for port in port_list.ports() {
            let Some(name_tok) = port
                .declarator()
                .and_then(|d| d.name())
                .or_else(|| last_ident_token(port.syntax()))
            else {
                continue;
            };
            let name = clean_ident(&name_tok);
            if name.is_empty() {
                continue;
            }
            let range = convert_range(name_tok.text_range());
            let signed = port
                .data_type()
                .map(|d| d.syntax().text().to_string())
                .is_some_and(|ty| crate::signals::is_syntactically_signed_type(&ty));
            ports.insert(name.clone());
            push_or_update_signal(
                &mut signals,
                &mut signal_indices,
                SvTimingSignal {
                    name: name.clone(),
                    kind: "Port".to_owned(),
                    start: u32::from(range.start()),
                    end: u32::from(range.end()),
                    dims: Vec::new(),
                    shape: None,
                    signed,
                },
            );
            collect_node_cdc_attrs(
                port.syntax(),
                AttrTarget::Port(vec![name]),
                &[],
                &mut raw_constraints,
            );
        }
    }

    // 3. Body declarations, instances (tracking generate block labels), and attributes.
    let mut gen_prefix = Vec::new();
    for item in module.items() {
        collect_timing_item(
            &item,
            &mut gen_prefix,
            &mut signals,
            &mut signal_indices,
            &mut ports,
            &mut regs,
            &mut instance_names,
            &mut instances,
            &mut raw_constraints,
        );
    }

    // 4. Resolve extracted CDC attributes against the module's ports, registers, and instances.
    let timing_constraints =
        resolve_cdc_constraints(&raw_constraints, &ports, &regs, &instance_names);

    Some(SvModuleTimingInfo {
        name: module_name,
        file: file.to_path_buf(),
        signals,
        instances,
        timing_constraints,
    })
}

#[derive(Clone, Debug)]
enum AttrTarget {
    Module,
    Port(Vec<String>),
    Register(Vec<String>),
    Instance(Vec<String>),
}

#[derive(Clone, Debug)]
enum RawCdcAttr {
    AsyncReg(AttrTarget),
    FalsePathBare(AttrTarget),
    FalsePathPair {
        from: (String, Vec<u32>),
        to: (String, Vec<u32>),
        gen_prefix: Vec<String>,
    },
    CdcMaxDelay {
        from: (String, Vec<u32>),
        to: (String, Vec<u32>),
        max_ps: Option<u64>,
        gen_prefix: Vec<String>,
    },
}

fn push_or_update_signal(
    signals: &mut Vec<SvTimingSignal>,
    indices: &mut HashMap<String, usize>,
    sig: SvTimingSignal,
) {
    if let Some(&existing) = indices.get(&sig.name) {
        // Non-ANSI port body declaration overrides untyped header span/kind when more specific.
        if signals[existing].kind == "Port" && sig.kind != "Port" {
            signals[existing].kind = sig.kind;
        }
        if sig.signed {
            signals[existing].signed = true;
        }
    } else {
        let idx = signals.len();
        indices.insert(sig.name.clone(), idx);
        signals.push(sig);
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_timing_item(
    item: &ast::Item,
    gen_prefix: &mut Vec<String>,
    signals: &mut Vec<SvTimingSignal>,
    signal_indices: &mut HashMap<String, usize>,
    ports: &mut HashSet<String>,
    regs: &mut HashSet<String>,
    instance_names: &mut HashSet<String>,
    instances: &mut Vec<SvTimingInstance>,
    raw_constraints: &mut Vec<RawCdcAttr>,
) {
    match item {
        ast::Item::PortDecl(port_decl) => {
            let signed = port_decl
                .data_type()
                .map(|d| d.syntax().text().to_string())
                .is_some_and(|ty| crate::signals::is_syntactically_signed_type(&ty));
            let mut names = Vec::new();
            for decl in port_decl.declarators() {
                if let Some(tok) = decl.name() {
                    let name = clean_ident(&tok);
                    if name.is_empty() {
                        continue;
                    }
                    let range = convert_range(tok.text_range());
                    ports.insert(name.clone());
                    push_or_update_signal(
                        signals,
                        signal_indices,
                        SvTimingSignal {
                            name: name.clone(),
                            kind: "Port".to_owned(),
                            start: u32::from(range.start()),
                            end: u32::from(range.end()),
                            dims: Vec::new(),
                            shape: None,
                            signed,
                        },
                    );
                    names.push(name);
                }
            }
            if !names.is_empty() {
                collect_node_cdc_attrs(
                    port_decl.syntax(),
                    AttrTarget::Port(names),
                    gen_prefix,
                    raw_constraints,
                );
            }
        }
        ast::Item::VarDecl(var_decl) => {
            // Skip `genvar` declarations; they are compile-time constants, not hardware signals.
            if var_decl
                .syntax()
                .children_with_tokens()
                .any(|el| el.kind() == SyntaxKind::GENVAR_KW)
            {
                return;
            }
            let kind = var_decl_signal_kind(var_decl.syntax());
            let signed = var_decl
                .data_type()
                .map(|d| d.syntax().text().to_string())
                .is_some_and(|ty| crate::signals::is_syntactically_signed_type(&ty));
            let mut names = Vec::new();
            for decl in var_decl.declarators() {
                if let Some(tok) = decl.name() {
                    let bare_name = clean_ident(&tok);
                    if bare_name.is_empty() {
                        continue;
                    }
                    let full_name = if gen_prefix.is_empty() {
                        bare_name.clone()
                    } else {
                        format!("{}.{bare_name}", gen_prefix.join("."))
                    };
                    let range = convert_range(tok.text_range());
                    regs.insert(full_name.clone());
                    push_or_update_signal(
                        signals,
                        signal_indices,
                        SvTimingSignal {
                            name: bare_name,
                            kind: kind.to_owned(),
                            start: u32::from(range.start()),
                            end: u32::from(range.end()),
                            dims: Vec::new(),
                            shape: None,
                            signed,
                        },
                    );
                    names.push(full_name);
                }
            }
            if !names.is_empty() {
                collect_node_cdc_attrs(
                    var_decl.syntax(),
                    AttrTarget::Register(names),
                    gen_prefix,
                    raw_constraints,
                );
            }
        }
        ast::Item::Instantiation(inst) => {
            let Some(module_name) = inst.type_ref().as_ref().and_then(type_ref_name) else {
                return;
            };
            let mut names = Vec::new();
            for instance in inst.instances() {
                let Some(tok) = instance.name() else {
                    continue;
                };
                let bare_name = clean_ident(&tok);
                if bare_name.is_empty() {
                    continue;
                }
                let full_name = if gen_prefix.is_empty() {
                    bare_name.clone()
                } else {
                    format!("{}.{bare_name}", gen_prefix.join("."))
                };
                let range = convert_range(tok.text_range());
                instance_names.insert(bare_name.clone());
                instance_names.insert(full_name.clone());
                names.push(full_name.clone());
                instances.push(SvTimingInstance {
                    instance_name: full_name,
                    module_name: module_name.clone(),
                    array_dims: instance.dimensions().count(),
                    start: u32::from(range.start()),
                    end: u32::from(range.end()),
                });
            }
            if !names.is_empty() {
                collect_node_cdc_attrs(
                    inst.syntax(),
                    AttrTarget::Instance(names),
                    gen_prefix,
                    raw_constraints,
                );
            }
        }
        ast::Item::GenerateRegion(region) => {
            for child in region.items() {
                collect_timing_item(
                    &child,
                    gen_prefix,
                    signals,
                    signal_indices,
                    ports,
                    regs,
                    instance_names,
                    instances,
                    raw_constraints,
                );
            }
        }
        ast::Item::Block(block) => {
            let label = block_label(block.syntax());
            if let Some(ref lbl) = label {
                gen_prefix.push(lbl.clone());
            }
            for child in block.items() {
                collect_timing_item(
                    &child,
                    gen_prefix,
                    signals,
                    signal_indices,
                    ports,
                    regs,
                    instance_names,
                    instances,
                    raw_constraints,
                );
            }
            if label.is_some() {
                gen_prefix.pop();
            }
        }
        ast::Item::IfStmt(if_stmt) => {
            for child in if_stmt.syntax().children().filter_map(ast::Item::cast) {
                collect_timing_item(
                    &child,
                    gen_prefix,
                    signals,
                    signal_indices,
                    ports,
                    regs,
                    instance_names,
                    instances,
                    raw_constraints,
                );
            }
        }
        ast::Item::ForStmt(for_stmt) => {
            for child in for_stmt.syntax().children().filter_map(ast::Item::cast) {
                collect_timing_item(
                    &child,
                    gen_prefix,
                    signals,
                    signal_indices,
                    ports,
                    regs,
                    instance_names,
                    instances,
                    raw_constraints,
                );
            }
        }
        ast::Item::CaseStmt(case_stmt) => {
            for case_item in case_stmt.case_items() {
                if let Some(child) = case_item.item() {
                    collect_timing_item(
                        &child,
                        gen_prefix,
                        signals,
                        signal_indices,
                        ports,
                        regs,
                        instance_names,
                        instances,
                        raw_constraints,
                    );
                }
            }
        }
        ast::Item::LabeledStmt(labeled) => {
            let label = labeled
                .syntax()
                .children_with_tokens()
                .filter_map(|el| el.into_token())
                .find(|tok| matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT))
                .map(|tok| clean_ident(&tok));
            if let Some(ref lbl) = label {
                gen_prefix.push(lbl.clone());
            }
            if let Some(child) = labeled.item() {
                collect_timing_item(
                    &child,
                    gen_prefix,
                    signals,
                    signal_indices,
                    ports,
                    regs,
                    instance_names,
                    instances,
                    raw_constraints,
                );
            }
            if label.is_some() {
                gen_prefix.pop();
            }
        }
        _ => {}
    }
}

fn var_decl_signal_kind(node: &SyntaxNode) -> &'static str {
    for el in node.descendants_with_tokens() {
        let SyntaxElement::Token(tok) = el else {
            continue;
        };
        match tok.kind() {
            SyntaxKind::WIRE_KW | SyntaxKind::TRI_KW => return "Wire",
            SyntaxKind::REG_KW => return "Reg",
            SyntaxKind::LOGIC_KW | SyntaxKind::BIT_KW => return "Logic",
            SyntaxKind::SEMICOLON | SyntaxKind::DECLARATOR => break,
            _ => {}
        }
    }
    "Logic"
}

fn block_label(block: &SyntaxNode) -> Option<String> {
    let mut saw_begin = false;
    let mut saw_colon = false;
    for el in block.children_with_tokens() {
        let SyntaxElement::Token(tok) = el else {
            continue;
        };
        if tok.kind().is_trivia() {
            continue;
        }
        if !saw_begin {
            if tok.kind() == SyntaxKind::BEGIN_KW {
                saw_begin = true;
            }
            continue;
        }
        if !saw_colon {
            if tok.kind() == SyntaxKind::COLON {
                saw_colon = true;
                continue;
            }
            return None;
        }
        if matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            return Some(clean_ident(&tok));
        }
        return None;
    }
    None
}

fn collect_node_cdc_attrs(
    node: &SyntaxNode,
    target: AttrTarget,
    gen_prefix: &[String],
    out: &mut Vec<RawCdcAttr>,
) {
    for attrs_node in node
        .children()
        .filter(|child| child.kind() == SyntaxKind::ATTRIBUTES)
    {
        for spec in attrs_node
            .children()
            .filter(|child| child.kind() == SyntaxKind::ATTRIBUTE_SPEC)
        {
            let Some((attr_name, attr_value)) = extract_attribute_spec(&spec) else {
                continue;
            };
            if attr_name.eq_ignore_ascii_case("ASYNC_REG") {
                if !matches!(target, AttrTarget::Module) && is_truthy_sv_attr(attr_value.as_deref())
                {
                    out.push(RawCdcAttr::AsyncReg(target.clone()));
                }
            } else if attr_name == "alchitry_cdc_max_delay" {
                if let Some(val) = attr_value.as_deref() {
                    for entry in val.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                        if let Some((from, to, max_ps)) = parse_sv_cdc_max_delay(entry) {
                            out.push(RawCdcAttr::CdcMaxDelay {
                                from,
                                to,
                                max_ps,
                                gen_prefix: gen_prefix.to_vec(),
                            });
                        }
                    }
                }
            } else if attr_name == "alchitry_false_path" {
                match attr_value.as_deref().map(str::trim) {
                    None | Some("") => {
                        if !matches!(target, AttrTarget::Module) {
                            out.push(RawCdcAttr::FalsePathBare(target.clone()));
                        }
                    }
                    Some(val)
                        if val.eq_ignore_ascii_case("true") || val == "1" || val == "1'b1" =>
                    {
                        if !matches!(target, AttrTarget::Module) {
                            out.push(RawCdcAttr::FalsePathBare(target.clone()));
                        }
                    }
                    Some(val)
                        if !val.eq_ignore_ascii_case("false") && val != "0" && val != "1'b0" =>
                    {
                        for entry in val.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                            if let Some((from, to)) = parse_sv_endpoint_pair(entry) {
                                out.push(RawCdcAttr::FalsePathPair {
                                    from,
                                    to,
                                    gen_prefix: gen_prefix.to_vec(),
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn extract_attribute_spec(spec: &SyntaxNode) -> Option<(String, Option<String>)> {
    let mut name: Option<String> = None;
    let mut saw_eq = false;
    let mut value_tokens: Vec<String> = Vec::new();

    for el in spec.descendants_with_tokens() {
        let SyntaxElement::Token(tok) = el else {
            continue;
        };
        if tok.kind().is_trivia() {
            continue;
        }
        if name.is_none() {
            if matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
                name = Some(clean_ident(&tok));
            }
            continue;
        }
        if !saw_eq {
            if tok.kind() == SyntaxKind::EQ {
                saw_eq = true;
            }
            continue;
        }
        if tok.kind() == SyntaxKind::STRING_LITERAL {
            let raw = tok.text();
            let unquoted = raw
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(raw);
            value_tokens.push(unquoted.to_owned());
        } else {
            value_tokens.push(tok.text().trim().to_owned());
        }
    }

    let name = name?;
    let value = saw_eq.then(|| value_tokens.join(" ").trim().to_owned());
    Some((name, value))
}

fn is_truthy_sv_attr(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        None => true,
        Some(v) => {
            !v.eq_ignore_ascii_case("false")
                && !v.eq_ignore_ascii_case("no")
                && v != "0"
                && v != "1'b0"
                && !v.is_empty()
        }
    }
}

type ParsedAttrEndpoint = (String, Vec<u32>);

fn parse_sv_cdc_max_delay(
    entry: &str,
) -> Option<(ParsedAttrEndpoint, ParsedAttrEndpoint, Option<u64>)> {
    if entry.contains("->") {
        let (pair_part, delay_part) = match entry.split_once(',') {
            Some((left, right)) => (left.trim(), Some(right.trim())),
            None => (entry.trim(), None),
        };
        let (from, to) = parse_sv_arrow_pair(pair_part)?;
        let max_ps = match delay_part {
            Some(d) if !d.is_empty() => Some(parse_sv_delay_clause(d)?),
            _ => None,
        };
        return Some((from, to, max_ps));
    }

    // Key-value syntax: `from=src, to=dst[, max=5ns | max_ns=5.0 | max_ps=5000]`.
    let mut from = None;
    let mut to = None;
    let mut max_ps = None;
    for part in entry.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (key, val) = part.split_once('=')?;
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        match key.as_str() {
            "from" | "src" => from = Some(parse_sv_attr_endpoint(val)?),
            "to" | "dst" => to = Some(parse_sv_attr_endpoint(val)?),
            "max" | "delay" | "max_ns" | "max_ps" | "max_us" => {
                max_ps = Some(parse_sv_delay_clause(part)?);
            }
            _ => {}
        }
    }
    Some((from?, to?, max_ps))
}

fn parse_sv_delay_clause(clause: &str) -> Option<u64> {
    let trimmed = clause.trim();
    if let Some((key, val)) = trimmed.split_once('=') {
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        return match key.as_str() {
            "max" | "delay" => parse_sv_positive_time_ps(val),
            "max_ns" => parse_scaled_positive_ps(val, 1_000.0),
            "max_ps" => parse_scaled_positive_ps(val, 1.0),
            "max_us" => parse_scaled_positive_ps(val, 1_000_000.0),
            _ => None,
        };
    }
    parse_sv_positive_time_ps(trimmed)
}

fn parse_scaled_positive_ps(val: &str, multiplier: f64) -> Option<u64> {
    let num: f64 = val.trim().parse().ok()?;
    if !num.is_finite() || num <= 0.0 {
        return None;
    }
    Some((num * multiplier).round() as u64)
}

fn parse_sv_endpoint_pair(entry: &str) -> Option<(ParsedAttrEndpoint, ParsedAttrEndpoint)> {
    if entry.contains("->") {
        return parse_sv_arrow_pair(entry);
    }
    let mut from = None;
    let mut to = None;
    for part in entry.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (key, val) = part.split_once('=')?;
        match key.trim().to_ascii_lowercase().as_str() {
            "from" | "src" => from = Some(parse_sv_attr_endpoint(val.trim())?),
            "to" | "dst" => to = Some(parse_sv_attr_endpoint(val.trim())?),
            _ => {}
        }
    }
    Some((from?, to?))
}

fn parse_sv_arrow_pair(text: &str) -> Option<(ParsedAttrEndpoint, ParsedAttrEndpoint)> {
    let (lhs, rhs) = text.split_once("->")?;
    if rhs.contains("->") {
        return None;
    }
    Some((
        parse_sv_attr_endpoint(lhs.trim())?,
        parse_sv_attr_endpoint(rhs.trim())?,
    ))
}

fn parse_sv_attr_endpoint(text: &str) -> Option<ParsedAttrEndpoint> {
    if text.is_empty() {
        return None;
    }
    let (name_part, mut rest) = match text.find('[') {
        Some(pos) => (&text[..pos], &text[pos..]),
        None => (text, ""),
    };
    let name = name_part.trim();
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
        || name.as_bytes()[0].is_ascii_digit()
    {
        return None;
    }
    let mut indices = Vec::new();
    while !rest.is_empty() {
        rest = rest.trim_start();
        let after_open = rest.strip_prefix('[')?;
        let close = after_open.find(']')?;
        let idx: u32 = after_open[..close].trim().parse().ok()?;
        indices.push(idx);
        rest = after_open[close + 1..].trim_start();
    }
    Some((name.to_owned(), indices))
}

fn parse_sv_positive_time_ps(raw: &str) -> Option<u64> {
    let trimmed = raw
        .trim()
        .strip_prefix("max")
        .map(str::trim_start)
        .and_then(|s| s.strip_prefix('='))
        .map(str::trim)
        .unwrap_or_else(|| raw.trim());
    let (num_str, multiplier) = if let Some(s) = trimmed.strip_suffix("ps") {
        (s.trim(), 1.0_f64)
    } else if let Some(s) = trimmed.strip_suffix("ns") {
        (s.trim(), 1_000.0_f64)
    } else {
        let s = trimmed.strip_suffix("us")?;
        (s.trim(), 1_000_000.0_f64)
    };
    parse_scaled_positive_ps(num_str, multiplier)
}

fn resolve_cdc_constraints(
    raw: &[RawCdcAttr],
    ports: &HashSet<String>,
    regs: &HashSet<String>,
    instances: &HashSet<String>,
) -> Vec<SvCdcConstraint> {
    let resolve_ep =
        |(name, indices): &(String, Vec<u32>), gen_prefix: &[String]| -> Option<SvCdcEndpoint> {
            if !gen_prefix.is_empty() && !name.contains('.') {
                let scoped = format!("{}.{name}", gen_prefix.join("."));
                if regs.contains(&scoped) {
                    return Some(SvCdcEndpoint {
                        name: scoped,
                        kind: SvCdcEndpointKind::Register,
                        indices: indices.clone(),
                    });
                }
                if instances.contains(&scoped) {
                    return Some(SvCdcEndpoint {
                        name: scoped,
                        kind: SvCdcEndpointKind::Instance,
                        indices: indices.clone(),
                    });
                }
            }
            let kind = if regs.contains(name) {
                SvCdcEndpointKind::Register
            } else if instances.contains(name) {
                SvCdcEndpointKind::Instance
            } else if ports.contains(name) {
                SvCdcEndpointKind::Port
            } else {
                return None;
            };
            Some(SvCdcEndpoint {
                name: name.clone(),
                kind,
                indices: indices.clone(),
            })
        };

    let mut out = Vec::new();
    for item in raw {
        match item {
            RawCdcAttr::AsyncReg(target) => match target {
                AttrTarget::Register(names) => {
                    for name in names {
                        out.push(SvCdcConstraint::AsyncReg {
                            endpoint: SvCdcEndpoint {
                                name: name.clone(),
                                kind: SvCdcEndpointKind::Register,
                                indices: Vec::new(),
                            },
                        });
                    }
                }
                AttrTarget::Instance(names) => {
                    for name in names {
                        out.push(SvCdcConstraint::AsyncReg {
                            endpoint: SvCdcEndpoint {
                                name: name.clone(),
                                kind: SvCdcEndpointKind::Instance,
                                indices: Vec::new(),
                            },
                        });
                    }
                }
                AttrTarget::Port(_) | AttrTarget::Module => {}
            },
            RawCdcAttr::FalsePathBare(target) => match target {
                AttrTarget::Port(names) => {
                    for name in names {
                        out.push(SvCdcConstraint::FalsePathEndpoint {
                            endpoint: SvCdcEndpoint {
                                name: name.clone(),
                                kind: SvCdcEndpointKind::Port,
                                indices: Vec::new(),
                            },
                        });
                    }
                }
                AttrTarget::Register(names) => {
                    for name in names {
                        out.push(SvCdcConstraint::FalsePathEndpoint {
                            endpoint: SvCdcEndpoint {
                                name: name.clone(),
                                kind: SvCdcEndpointKind::Register,
                                indices: Vec::new(),
                            },
                        });
                    }
                }
                AttrTarget::Instance(names) => {
                    for name in names {
                        out.push(SvCdcConstraint::FalsePathEndpoint {
                            endpoint: SvCdcEndpoint {
                                name: name.clone(),
                                kind: SvCdcEndpointKind::Instance,
                                indices: Vec::new(),
                            },
                        });
                    }
                }
                AttrTarget::Module => {}
            },
            RawCdcAttr::FalsePathPair {
                from,
                to,
                gen_prefix,
            } => {
                if let (Some(from), Some(to)) =
                    (resolve_ep(from, gen_prefix), resolve_ep(to, gen_prefix))
                {
                    out.push(SvCdcConstraint::FalsePath { from, to });
                }
            }
            RawCdcAttr::CdcMaxDelay {
                from,
                to,
                max_ps,
                gen_prefix,
            } => {
                if let (Some(from), Some(to)) =
                    (resolve_ep(from, gen_prefix), resolve_ep(to, gen_prefix))
                {
                    out.push(SvCdcConstraint::CdcMaxDelay {
                        from,
                        to,
                        max_ps: *max_ps,
                    });
                }
            }
        }
    }
    out
}

fn last_ident_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|el| el.into_token())
        .filter(|tok| matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT))
        .last()
}

fn convert_range(range: TextRange) -> TextRange {
    TextRange::new(
        TextSize::from(u32::from(range.start())),
        TextSize::from(u32::from(range.end())),
    )
}

fn clean_ident(token: &SyntaxToken) -> String {
    let text = token.text().trim();
    text.strip_prefix('\\').unwrap_or(text).to_owned()
}

fn type_ref_name(type_ref: &ast::TypeRef) -> Option<String> {
    let token = type_ref
        .syntax()
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| matches!(token.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT))?;
    Some(clean_ident(&token))
}

fn dimension_strings(dims: impl Iterator<Item = ast::Dimension>) -> Vec<String> {
    dims.filter_map(|dim| {
        let raw = dim.syntax().text().to_string();
        let trimmed = raw.trim();
        let inner = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(trimmed)
            .trim();
        (!inner.is_empty()).then(|| inner.to_owned())
    })
    .collect()
}

fn extract_module_summary(module: &ast::ModuleDecl) -> Option<SvModuleSummary> {
    let name_token = module.name()?;
    let mut instances = Vec::new();
    for item in module.items() {
        collect_item_instances(&item, &mut instances);
    }
    Some(SvModuleSummary {
        name: clean_ident(&name_token),
        name_range: convert_range(name_token.text_range()),
        instances,
    })
}

fn collect_item_instances(item: &ast::Item, out: &mut Vec<SvInstanceSummary>) {
    match item {
        ast::Item::Instantiation(inst) => {
            let Some(module_name) = inst.type_ref().as_ref().and_then(type_ref_name) else {
                return;
            };
            for instance in inst.instances() {
                let Some(name_token) = instance.name() else {
                    continue;
                };
                out.push(SvInstanceSummary {
                    module_name: module_name.clone(),
                    instance_name: clean_ident(&name_token),
                    array_dims: dimension_strings(instance.dimensions()),
                    range: convert_range(name_token.text_range()),
                });
            }
        }
        ast::Item::GenerateRegion(region) => {
            for child in region.items() {
                collect_item_instances(&child, out);
            }
        }
        ast::Item::Block(block) => {
            for child in block.items() {
                collect_item_instances(&child, out);
            }
        }
        ast::Item::IfStmt(if_stmt) => {
            for child in if_stmt.syntax().children().filter_map(ast::Item::cast) {
                collect_item_instances(&child, out);
            }
        }
        ast::Item::ForStmt(for_stmt) => {
            for child in for_stmt.syntax().children().filter_map(ast::Item::cast) {
                collect_item_instances(&child, out);
            }
        }
        ast::Item::CaseStmt(case_stmt) => {
            for case_item in case_stmt.case_items() {
                if let Some(child) = case_item.item() {
                    collect_item_instances(&child, out);
                }
            }
        }
        ast::Item::LabeledStmt(labeled) => {
            if let Some(child) = labeled.item() {
                collect_item_instances(&child, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use alchitry_diagnostics::FileId;

    use super::{
        SvCdcConstraint, SvCdcEndpoint, SvCdcEndpointKind, SvTimingShape, extract_module_summaries,
        extract_sv_timing_info, order_sv_sources, verilog_file_uses_sv_constructs,
    };
    use crate::SvSource;

    #[test]
    fn extracts_sv_module_summaries_including_arrayed_and_generated_instances() {
        let src = r#"
module top #(parameter WIDTH = 8) (
    input logic clk,
    output logic [WIDTH-1:0] out
);
    localparam COUNT = 2;
    sub_mod #(.W(WIDTH)) u_sub (.clk(clk));
    counter u_cnt [COUNT-1:0] (.clk(clk));
    generate
        if (WIDTH > 4) begin : gen_extra
            extra_mod u_extra (.clk(clk));
        end
    endgenerate
endmodule
"#;
        let summaries = extract_module_summaries(Path::new("top.sv"), src);
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].name, "top");
        assert_eq!(summaries[0].instances.len(), 3);
        assert_eq!(summaries[0].instances[0].module_name, "sub_mod");
        assert_eq!(summaries[0].instances[0].instance_name, "u_sub");
        assert!(summaries[0].instances[0].array_dims.is_empty());

        assert_eq!(summaries[0].instances[1].module_name, "counter");
        assert_eq!(summaries[0].instances[1].instance_name, "u_cnt");
        assert_eq!(summaries[0].instances[1].array_dims, vec!["COUNT-1:0"]);

        assert_eq!(summaries[0].instances[2].module_name, "extra_mod");
        assert_eq!(summaries[0].instances[2].instance_name, "u_extra");
    }

    #[test]
    fn orders_sv_sources_with_lucid_globals_first_package_chains_and_cycle_resilience() {
        let files = vec![
            (
                PathBuf::from("a_top.sv"),
                "module top; import mid_pkg::*; logic x = leaf_pkg::V; endmodule\n",
            ),
            (
                PathBuf::from("m_mid_pkg.sv"),
                "package mid_pkg; import base_pkg::*; localparam int M = base_pkg::B + 1; endpackage\n",
            ),
            (
                PathBuf::from("z_base_pkg.sv"),
                "package base_pkg; localparam int B = 4; endpackage\n",
            ),
            (
                PathBuf::from("lucid_globals.sv"),
                "package lucid_globals; localparam int G = 1; endpackage\n",
            ),
            (
                PathBuf::from("b_leaf_pkg.sv"),
                "package leaf_pkg; localparam int V = mid_pkg::M; endpackage\n",
            ),
        ];

        let order = order_sv_sources(&files, |(p, _)| p.as_path(), |(_, t)| t);
        let ordered_names: Vec<&str> = order
            .iter()
            .map(|&i| files[i].0.to_str().unwrap())
            .collect();
        assert_eq!(
            ordered_names,
            vec![
                "lucid_globals.sv",
                "z_base_pkg.sv",
                "m_mid_pkg.sv",
                "b_leaf_pkg.sv",
                "a_top.sv",
            ]
        );

        // Cyclic package references must still terminate deterministically without dropping any file.
        let cyclic = vec![
            (
                PathBuf::from("p2.sv"),
                "package p2; import p1::*; endpackage\n",
            ),
            (
                PathBuf::from("p1.sv"),
                "package p1; import p2::*; endpackage\n",
            ),
            (
                PathBuf::from("top.sv"),
                "module top; import p1::*; endmodule\n",
            ),
        ];
        let cyc_order = order_sv_sources(&cyclic, |(p, _)| p.as_path(), |(_, t)| t);
        assert_eq!(cyc_order.len(), 3);
        assert_eq!(cyclic[cyc_order[0]].0, Path::new("p1.sv"));
        assert_eq!(cyclic[cyc_order[1]].0, Path::new("p2.sv"));
        assert_eq!(cyclic[cyc_order[2]].0, Path::new("top.sv"));
    }

    #[test]
    fn distinguishes_verilog_2001_with_sv_keyword_identifiers_from_systemverilog() {
        let verilog_2001 = r#"
module legacy_v2001 (
    input wire clk,
    input wire logic,
    output reg bit,
    output reg [3:0] int
);
    wire type;
    wire priority;
    assign type = logic & priority;
    always @(posedge clk) begin
        bit <= type;
        int <= {4{logic}};
    end
endmodule
"#;
        assert!(!verilog_file_uses_sv_constructs(verilog_2001));

        assert!(verilog_file_uses_sv_constructs(
            "module m (input logic clk); always_ff @(posedge clk) ; endmodule"
        ));
        assert!(verilog_file_uses_sv_constructs(
            "module m; logic [7:0] cnt; endmodule"
        ));
        assert!(verilog_file_uses_sv_constructs(
            "module m; wire [7:0] a = '0; endmodule"
        ));
        assert!(verilog_file_uses_sv_constructs(
            "module m; sub u0 (.*); endmodule"
        ));
        // Comment mentioning `always_ff` must not falsely classify Verilog-2001 as SV.
        assert!(!verilog_file_uses_sv_constructs(
            "// note: could be always_ff\nmodule m(input wire clk); endmodule\n"
        ));
        // Indexing an identifier named `logic` in an expression must stay Verilog-2001.
        assert!(!verilog_file_uses_sv_constructs(
            "module m(input wire [3:0] logic, output reg y); always @(*) if (logic[0]) y = (logic[1]); else y = 1'b0; endmodule\n"
        ));
        // Multi-dimensional packed SV logic declaration must classify as SV.
        assert!(verilog_file_uses_sv_constructs(
            "module m; logic [3:0][7:0] arr; endmodule\n"
        ));
        // SV compound assignment and wildcard inequality operators must classify as SV.
        assert!(verilog_file_uses_sv_constructs(
            "module m; reg [3:0] a, b; initial a &= b; endmodule\n"
        ));
        assert!(verilog_file_uses_sv_constructs(
            "module m; wire [3:0] a, b; wire y = (a !=? b); endmodule\n"
        ));
    }

    #[test]
    fn extracts_sv_timing_signals_shapes_generate_instances_and_cdc_attributes() {
        let src = r#"
typedef struct packed {
    logic       valid;
    logic [7:0] data;
} pkt_t;

(* alchitry_cdc_max_delay = "src_reg -> sync_ff, 5ns; from=in_async, to=u_sync" *)
(* alchitry_false_path = "rst_n -> sync_ff" *)
module cdc_top (
    input  logic clk,
    (* alchitry_false_path *)
    input  logic rst_n,
    input  logic in_async,
    output logic out_bit
);
    (* ASYNC_REG = "TRUE" *)
    logic [1:0] sync_ff;
    (* ASYNC_REG = "FALSE" *)
    logic ignored_ff;
    logic [7:0] src_reg;
    pkt_t pkt_q;

    (* ASYNC_REG = "TRUE" *)
    sync_cell u_sync (.clk(clk));

    generate
        for (genvar i = 0; i < 2; i++) begin : gen_lane
            worker u_work (.clk(clk));
        end
    endgenerate

    assign out_bit = sync_ff[1] ^ ignored_ff ^ src_reg[0] ^ pkt_q.valid;
endmodule
"#;
        let sources = vec![SvSource {
            file: FileId(1),
            path: PathBuf::from("source/cdc_top.sv"),
            text: src.to_owned(),
        }];
        let infos = extract_sv_timing_info(&sources, &[], &[], &[], &[]);
        assert_eq!(infos.len(), 1);
        let info = &infos[0];
        assert_eq!(info.name, "cdc_top");
        assert_eq!(info.file, PathBuf::from("source/cdc_top.sv"));

        // Elaborated shapes for vector and packed struct signals.
        let src_reg = info.signals.iter().find(|s| s.name == "src_reg").unwrap();
        assert_eq!(src_reg.shape, Some(SvTimingShape::Bits { width: 8 }));
        assert_eq!(
            &src[src_reg.start as usize..src_reg.end as usize],
            "src_reg"
        );

        let pkt_q = info.signals.iter().find(|s| s.name == "pkt_q").unwrap();
        assert!(matches!(pkt_q.shape, Some(SvTimingShape::Struct { .. })));

        // Generate-prefixed instance name recorded accurately.
        assert!(
            info.instances
                .iter()
                .any(|inst| inst.instance_name == "gen_lane.u_work" && inst.module_name == "worker"),
            "instances: {:?}",
            info.instances
        );

        // CDC constraints extracted accurately (and ASYNC_REG = "FALSE" ignored).
        assert!(
            info.timing_constraints
                .contains(&SvCdcConstraint::AsyncReg {
                    endpoint: SvCdcEndpoint {
                        name: "sync_ff".to_owned(),
                        kind: SvCdcEndpointKind::Register,
                        indices: Vec::new(),
                    },
                })
        );
        assert!(!info.timing_constraints.iter().any(|c| matches!(
            c,
            SvCdcConstraint::AsyncReg { endpoint } if endpoint.name == "ignored_ff"
        )));
        assert!(
            info.timing_constraints
                .contains(&SvCdcConstraint::AsyncReg {
                    endpoint: SvCdcEndpoint {
                        name: "u_sync".to_owned(),
                        kind: SvCdcEndpointKind::Instance,
                        indices: Vec::new(),
                    },
                })
        );
        assert!(
            info.timing_constraints
                .contains(&SvCdcConstraint::CdcMaxDelay {
                    from: SvCdcEndpoint {
                        name: "src_reg".to_owned(),
                        kind: SvCdcEndpointKind::Register,
                        indices: Vec::new(),
                    },
                    to: SvCdcEndpoint {
                        name: "sync_ff".to_owned(),
                        kind: SvCdcEndpointKind::Register,
                        indices: Vec::new(),
                    },
                    max_ps: Some(5_000),
                })
        );
        assert!(
            info.timing_constraints
                .contains(&SvCdcConstraint::CdcMaxDelay {
                    from: SvCdcEndpoint {
                        name: "in_async".to_owned(),
                        kind: SvCdcEndpointKind::Port,
                        indices: Vec::new(),
                    },
                    to: SvCdcEndpoint {
                        name: "u_sync".to_owned(),
                        kind: SvCdcEndpointKind::Instance,
                        indices: Vec::new(),
                    },
                    max_ps: None,
                })
        );
        assert!(
            info.timing_constraints
                .contains(&SvCdcConstraint::FalsePath {
                    from: SvCdcEndpoint {
                        name: "rst_n".to_owned(),
                        kind: SvCdcEndpointKind::Port,
                        indices: Vec::new(),
                    },
                    to: SvCdcEndpoint {
                        name: "sync_ff".to_owned(),
                        kind: SvCdcEndpointKind::Register,
                        indices: Vec::new(),
                    },
                })
        );
        assert!(
            info.timing_constraints
                .contains(&SvCdcConstraint::FalsePathEndpoint {
                    endpoint: SvCdcEndpoint {
                        name: "rst_n".to_owned(),
                        kind: SvCdcEndpointKind::Port,
                        indices: Vec::new(),
                    },
                })
        );
    }

    #[test]
    fn extracts_generate_scoped_cdc_attributes() {
        let src = r#"
module gen_cdc (
    input  logic       clk,
    input  logic [1:0] in_async,
    output logic [1:0] out_q
);
    generate
        for (genvar i = 0; i < 2; i++) begin : gen_lane
            (* ASYNC_REG = "TRUE" *)
            (* alchitry_cdc_max_delay = "in_async -> sync_ff, 5ns" *)
            logic [1:0] sync_ff;

            (* alchitry_false_path = "True" *)
            sync_cell u_sync (.clk(clk), .d(in_async[i]), .q(out_q[i]));
        end
    endgenerate
endmodule
"#;
        let sources = vec![SvSource {
            file: FileId(1),
            path: PathBuf::from("source/gen_cdc.sv"),
            text: src.to_owned(),
        }];
        let infos = extract_sv_timing_info(&sources, &[], &[], &[], &[]);
        assert_eq!(infos.len(), 1);
        let info = &infos[0];

        assert!(
            info.timing_constraints
                .contains(&SvCdcConstraint::AsyncReg {
                    endpoint: SvCdcEndpoint {
                        name: "gen_lane.sync_ff".to_owned(),
                        kind: SvCdcEndpointKind::Register,
                        indices: Vec::new(),
                    },
                }),
            "constraints: {:?}",
            info.timing_constraints
        );
        assert!(
            info.timing_constraints
                .contains(&SvCdcConstraint::CdcMaxDelay {
                    from: SvCdcEndpoint {
                        name: "in_async".to_owned(),
                        kind: SvCdcEndpointKind::Port,
                        indices: Vec::new(),
                    },
                    to: SvCdcEndpoint {
                        name: "gen_lane.sync_ff".to_owned(),
                        kind: SvCdcEndpointKind::Register,
                        indices: Vec::new(),
                    },
                    max_ps: Some(5_000),
                }),
            "constraints: {:?}",
            info.timing_constraints
        );
        assert!(
            info.timing_constraints
                .contains(&SvCdcConstraint::FalsePathEndpoint {
                    endpoint: SvCdcEndpoint {
                        name: "gen_lane.u_sync".to_owned(),
                        kind: SvCdcEndpointKind::Instance,
                        indices: Vec::new(),
                    },
                }),
            "constraints: {:?}",
            info.timing_constraints
        );
    }

    #[test]
    fn arrow_cdc_max_ns_and_async_reg_on_port_is_skipped() {
        let src = r#"
(* alchitry_cdc_max_delay = "in_async->sync_ff, max_ns=5" *)
module cdc_arrow (
    (* ASYNC_REG = "TRUE" *) input logic in_async,
    input logic clk,
    output logic out_q
);
    (* ASYNC_REG = "TRUE" *) logic sync_ff;
    always_ff @(posedge clk) sync_ff <= in_async;
    assign out_q = sync_ff;
endmodule
"#;
        let infos = extract_sv_timing_info(
            &[SvSource {
                file: FileId(1),
                path: PathBuf::from("cdc_arrow.sv"),
                text: src.to_owned(),
            }],
            &[],
            &[],
            &[],
            &[],
        );
        let info = infos
            .iter()
            .find(|m| m.name == "cdc_arrow")
            .expect("module");
        // Arrow form with `max_ns=5` must parse as 5000 ps.
        assert!(
            info.timing_constraints
                .contains(&SvCdcConstraint::CdcMaxDelay {
                    from: SvCdcEndpoint {
                        name: "in_async".to_owned(),
                        kind: SvCdcEndpointKind::Port,
                        indices: Vec::new(),
                    },
                    to: SvCdcEndpoint {
                        name: "sync_ff".to_owned(),
                        kind: SvCdcEndpointKind::Register,
                        indices: Vec::new(),
                    },
                    max_ps: Some(5_000),
                }),
            "expected arrow max_ns=5 constraint, got: {:?}",
            info.timing_constraints
        );
        // `ASYNC_REG` on register `sync_ff` is emitted, but `ASYNC_REG` on port `in_async` is NOT.
        assert!(info.timing_constraints.iter().any(|c| matches!(
            c,
            SvCdcConstraint::AsyncReg { endpoint } if endpoint.name == "sync_ff"
        )));
        assert!(!info.timing_constraints.iter().any(|c| matches!(
            c,
            SvCdcConstraint::AsyncReg { endpoint } if endpoint.name == "in_async"
        )));
    }
}
