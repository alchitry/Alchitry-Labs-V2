//! Signal tree construction, clock/reset candidate extraction, and manual probe
//! expression validation for the Hardware Debugger panel.

use std::collections::{HashMap, HashSet};

use alchitry_project::{DebugConfig, DesignHierarchy, HierarchyNode, Language};

const MAX_HIERARCHY_DEPTH: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SignalTreeLeaf {
    pub(super) local_name: String,
    pub(super) full_path: String,
    pub(super) kind_label: &'static str,
    pub(super) width_hint: Option<String>,
    pub(super) width_bits: Option<u32>,
    pub(super) unsupported_reason: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub(super) struct SignalTreeNode {
    pub(super) node_id: String,
    pub(super) instance_label: String,
    pub(super) module_name: String,
    pub(super) unsupported_reason: Option<&'static str>,
    pub(super) signals: Vec<SignalTreeLeaf>,
    pub(super) children: Vec<SignalTreeNode>,
}

#[derive(Clone, Debug)]
pub(super) struct ClockCandidate {
    pub(super) full_path: String,
    pub(super) kind_label: &'static str,
    pub(super) likely_clock: bool,
}

#[derive(Clone, Debug)]
pub(super) struct ResetCandidate {
    pub(super) full_path: String,
    pub(super) kind_label: &'static str,
    pub(super) likely_reset: bool,
}

pub(super) enum VisibleSignalTreeRow {
    Module {
        node_id: String,
        instance_label: String,
        module_name: String,
        depth: usize,
        expanded: bool,
        signal_count: usize,
        child_count: usize,
        probed_count: usize,
        unsupported_reason: Option<&'static str>,
    },
    Signal {
        local_name: String,
        full_path: String,
        kind_label: &'static str,
        width_hint: Option<String>,
        depth: usize,
        checked: bool,
        unsupported_reason: Option<&'static str>,
    },
}

/// Parses resolved Lucid array/bus dimensions such as `"[8]"` or `"[4][8]"` into
/// total bit count. Returns `Some(1)` for scalar signals (`None`), and `None` when any
/// dimension is symbolic/unresolved so parameterized buses are never misclassified as
/// 1-bit clock candidates.
pub(super) fn parse_width_hint_bits(hint: Option<&str>) -> Option<u32> {
    let Some(raw) = hint else {
        return Some(1);
    };
    let mut total: u32 = 1;
    let mut found_dim = false;
    let mut rest = raw;
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        let close = after_open.find(']')?;
        let dim_str = after_open[..close].trim();
        let dim = dim_str.parse::<u32>().ok().filter(|&v| v > 0)?;
        total = total.saturating_mul(dim);
        found_dim = true;
        rest = &after_open[close + 1..];
    }
    found_dim.then_some(total)
}

pub(super) fn collect_signal_widths(node: &SignalTreeNode, out: &mut HashMap<String, u32>) {
    for sig in &node.signals {
        if let Some(bits) = sig.width_bits {
            out.insert(sig.full_path.clone(), bits);
        }
    }
    for child in &node.children {
        collect_signal_widths(child, out);
    }
}

pub(crate) fn collect_debug_probe_paths(config: &DebugConfig) -> HashSet<String> {
    config
        .domains
        .iter()
        .flat_map(|domain| domain.signals.iter().map(|sig| sig.path.clone()))
        .collect()
}

pub(super) fn default_clock_signal_from_tree(root: Option<&SignalTreeNode>) -> String {
    if let Some(root) = root {
        let candidates = collect_clock_candidates(root);
        if let Some(clk) = candidates.iter().find(|c| c.likely_clock) {
            return clk.full_path.clone();
        }
        if let Some(first) = candidates.first() {
            return first.full_path.clone();
        }
    }
    "clk".to_owned()
}

pub(crate) fn default_clock_signal_for_project(
    hierarchy: &DesignHierarchy,
    documents: &crate::services::document::DocumentStore,
) -> String {
    let tree = hierarchy
        .root
        .as_ref()
        .and_then(|root| build_signal_tree(root, "", 0, documents, hierarchy));
    default_clock_signal_from_tree(tree.as_ref())
}

pub(super) fn collect_clock_candidates(node: &SignalTreeNode) -> Vec<ClockCandidate> {
    fn walk(node: &SignalTreeNode, out: &mut Vec<ClockCandidate>) {
        for sig in &node.signals {
            if sig.unsupported_reason.is_some() {
                continue;
            }
            let lower = sig.local_name.to_ascii_lowercase();
            let likely_clock = lower.contains("clk") || lower.contains("clock");
            if sig.width_bits == Some(1) || (sig.width_bits.is_none() && likely_clock) {
                out.push(ClockCandidate {
                    full_path: sig.full_path.clone(),
                    kind_label: sig.kind_label,
                    likely_clock,
                });
            }
        }
        for child in &node.children {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    walk(node, &mut out);
    out
}

pub(super) fn is_active_low_reset_name(name: &str) -> bool {
    let tokens: Vec<String> = name
        .split('_')
        .filter(|seg| !seg.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if tokens.is_empty() {
        return false;
    }
    let has_reset_token = tokens.iter().any(|t| {
        matches!(
            t.as_str(),
            "rst"
                | "reset"
                | "arst"
                | "srst"
                | "rstn"
                | "resetn"
                | "arstn"
                | "srstn"
                | "nrst"
                | "nreset"
        )
    });
    if !has_reset_token {
        return false;
    }
    tokens.iter().any(|t| {
        matches!(
            t.as_str(),
            "n" | "b" | "l" | "rstn" | "resetn" | "arstn" | "srstn" | "nrst" | "nreset"
        )
    })
}

pub(super) fn collect_reset_candidates(node: &SignalTreeNode) -> Vec<ResetCandidate> {
    fn walk(node: &SignalTreeNode, out: &mut Vec<ResetCandidate>) {
        for sig in &node.signals {
            if sig.unsupported_reason.is_some() || is_active_low_reset_name(&sig.local_name) {
                continue;
            }
            let lower = sig.local_name.to_ascii_lowercase();
            let likely_reset = lower.contains("rst") || lower.contains("reset");
            if sig.width_bits == Some(1) || (sig.width_bits.is_none() && likely_reset) {
                out.push(ResetCandidate {
                    full_path: sig.full_path.clone(),
                    kind_label: sig.kind_label,
                    likely_reset,
                });
            }
        }
        for child in &node.children {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    walk(node, &mut out);
    out
}

pub(super) fn validate_manual_probe_expr(
    expr: &str,
    tree: Option<&SignalTreeNode>,
) -> Result<(), String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err("Probe expression cannot be empty.".to_owned());
    }
    let mut depth = 0usize;
    let mut prev_dot = false;
    let mut prev_close_brack = false;
    let mut bracket_has_content: Vec<bool> = Vec::new();
    let mut saw_ident = false;
    for (idx, ch) in trimmed.char_indices() {
        match ch {
            '[' => {
                if !saw_ident || prev_dot {
                    return Err(format!("Invalid probe expression `{trimmed}`."));
                }
                if let Some(has_content) = bracket_has_content.last_mut() {
                    *has_content = true;
                }
                depth += 1;
                bracket_has_content.push(false);
                prev_dot = false;
                prev_close_brack = false;
            }
            ']' => {
                if depth == 0 {
                    return Err(format!("Unmatched `]` in probe expression `{trimmed}`."));
                }
                if !bracket_has_content.pop().unwrap_or(false) {
                    return Err(format!("Empty `[]` in probe expression `{trimmed}`."));
                }
                depth -= 1;
                prev_dot = false;
                prev_close_brack = depth == 0;
            }
            '.' if depth == 0 => {
                if idx == 0 || prev_dot || idx + 1 == trimmed.len() {
                    return Err(format!("Invalid `.` in probe expression `{trimmed}`."));
                }
                prev_dot = true;
                prev_close_brack = false;
            }
            c if depth > 0 => {
                if !(c.is_ascii_alphanumeric()
                    || matches!(
                        c,
                        '_' | ':' | '+' | '-' | ' ' | '\t' | '$' | '(' | ')' | '*' | '/' | '.'
                    ))
                {
                    return Err(format!(
                        "Unsupported character `{c}` in probe slice `{trimmed}`."
                    ));
                }
                if !c.is_ascii_whitespace()
                    && let Some(has_content) = bracket_has_content.last_mut()
                {
                    *has_content = true;
                }
            }
            c if c.is_ascii_alphanumeric() || matches!(c, '_' | '$') => {
                if prev_close_brack {
                    return Err(format!(
                        "Missing `.` after `]` in probe expression `{trimmed}`."
                    ));
                }
                if (idx == 0 || prev_dot) && c.is_ascii_digit() {
                    return Err(format!(
                        "Invalid identifier segment in probe expression `{trimmed}`."
                    ));
                }
                saw_ident = true;
                prev_dot = false;
            }
            other => {
                return Err(format!(
                    "Unsupported character `{other}` in probe expression `{trimmed}`."
                ));
            }
        }
    }
    if depth != 0 || !saw_ident {
        return Err(format!("Unclosed `[` in probe expression `{trimmed}`."));
    }

    if let Some(root) = tree
        && let Some(reason) = find_unsupported_probe_reason(root, trimmed)
    {
        return Err(reason);
    }
    Ok(())
}

fn find_unsupported_probe_reason(node: &SignalTreeNode, expr: &str) -> Option<String> {
    if let Some(reason) = &node.unsupported_reason {
        let prefix_match = !node.node_id.is_empty()
            && (expr == node.node_id
                || expr.starts_with(&format!("{}.", node.node_id))
                || expr.starts_with(&format!("{}[", node.node_id)));
        let base_label = node
            .node_id
            .split('[')
            .next()
            .filter(|base| !base.is_empty() && *base != node.node_id);
        let array_match = base_label.is_some_and(|base| expr.starts_with(&format!("{base}[")));
        if prefix_match || array_match {
            return Some((*reason).to_owned());
        }
    }
    for sig in &node.signals {
        if let Some(reason) = &sig.unsupported_reason
            && (expr == sig.full_path
                || expr.starts_with(&format!("{}.", sig.full_path))
                || expr.starts_with(&format!("{}[", sig.full_path)))
        {
            return Some((*reason).to_owned());
        }
    }
    for child in &node.children {
        if let Some(reason) = find_unsupported_probe_reason(child, expr) {
            return Some(reason);
        }
    }
    None
}

pub(super) fn build_signal_tree(
    node: &HierarchyNode,
    prefix: &str,
    depth: usize,
    documents: &crate::services::document::DocumentStore,
    hierarchy: &DesignHierarchy,
) -> Option<SignalTreeNode> {
    build_signal_tree_inner(node, prefix, depth, None, documents, hierarchy)
}

fn build_signal_tree_inner(
    node: &HierarchyNode,
    prefix: &str,
    depth: usize,
    inherited_unsupported: Option<&'static str>,
    documents: &crate::services::document::DocumentStore,
    hierarchy: &DesignHierarchy,
) -> Option<SignalTreeNode> {
    if node.is_cycle || depth > MAX_HIERARCHY_DEPTH {
        return None;
    }

    let unsupported_reason = inherited_unsupported.or_else(|| {
        if node.is_generate_block && node.instance_name.contains('[') {
            Some("Tapping signals inside `generate for` loop instances is not yet supported.")
        } else if !node.is_generate_block && !node.array_dims.is_empty() {
            Some("Tapping signals inside arrayed instances is not yet supported.")
        } else {
            None
        }
    });

    let mut signals = Vec::new();
    let mut seen_local = HashSet::new();
    if !node.is_generate_block {
        let doc = node.definition.and_then(|def| documents.get(def.file));
        if let Some(doc) = doc
            && doc.language == Language::Lucid
        {
            let raw_signals = extract_lucid_module_signals(&doc.text, &node.module_name);
            collect_module_signal_leaves(
                &raw_signals,
                prefix,
                hierarchy,
                &mut seen_local,
                &mut signals,
            );
        } else if let Some(elab_sigs) = hierarchy.instance_signals(prefix) {
            collect_hierarchy_signal_leaves(elab_sigs, prefix, &mut seen_local, &mut signals);
        } else if let Some(doc) = doc
            && doc.language == Language::SystemVerilog
        {
            let sv_sigs = alchitry_project::extract_sv_module_signals(
                &doc.path,
                &doc.text,
                &node.module_name,
            );
            collect_sv_fallback_signal_leaves(&sv_sigs, prefix, &mut seen_local, &mut signals);
        }
    }
    if let Some(reason) = unsupported_reason {
        for sig in &mut signals {
            sig.unsupported_reason = Some(reason);
        }
    }

    let mut children = Vec::new();
    for child in &node.children {
        let seg = if child.array_dims.is_empty() {
            child.instance_name.clone()
        } else {
            format!("{}[0]", child.instance_name)
        };
        let next_prefix = if prefix.is_empty() {
            seg
        } else {
            format!("{prefix}.{seg}")
        };
        if let Some(child_node) = build_signal_tree_inner(
            child,
            &next_prefix,
            depth + 1,
            unsupported_reason,
            documents,
            hierarchy,
        ) {
            children.push(child_node);
        }
    }

    if signals.is_empty() && children.is_empty() {
        return None;
    }

    let (instance_label, module_name) = if node.is_generate_block {
        (node.instance_name.clone(), "generate".to_owned())
    } else if depth == 0 {
        (node.module_name.clone(), node.module_name.clone())
    } else if node.array_dims.is_empty() {
        (node.instance_name.clone(), node.module_name.clone())
    } else {
        (
            format!("{}[0]", node.instance_name),
            node.module_name.clone(),
        )
    };

    Some(SignalTreeNode {
        node_id: prefix.to_owned(),
        instance_label,
        module_name,
        unsupported_reason,
        signals,
        children,
    })
}

#[derive(Clone, Debug)]
struct RawModuleSignal {
    name: String,
    kind_label: &'static str,
    suffix: &'static str,
    raw_width: Option<String>,
}

fn format_lucid_width(width: Option<lucid_syntax::ast::SignalWidth>) -> Option<String> {
    let width = width?;
    let text = width.syntax().text().to_string();
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn collect_lucid_ports(port_list: lucid_syntax::ast::PortList, out: &mut Vec<RawModuleSignal>) {
    for port in port_list.ports() {
        let Some(pname) = port.name() else {
            continue;
        };
        let name = pname.text();
        if name.is_empty() {
            continue;
        }
        let kind_label = match port
            .direction()
            .and_then(|dir| dir.token())
            .map(|tok| tok.kind())
        {
            Some(lucid_syntax::SyntaxKind::INPUT_KW) => "in",
            Some(lucid_syntax::SyntaxKind::OUTPUT_KW) => "out",
            Some(lucid_syntax::SyntaxKind::INOUT_KW) => "inout",
            _ => "port",
        };
        out.push(RawModuleSignal {
            name,
            kind_label,
            suffix: "",
            raw_width: format_lucid_width(port.width()),
        });
    }
}

fn collect_lucid_body_signals(syntax: &lucid_syntax::SyntaxNode, out: &mut Vec<RawModuleSignal>) {
    for child in syntax.children() {
        if let Some(sig) = lucid_syntax::ast::SigDec::cast(child.clone()) {
            if let Some(name) = sig.name() {
                let text = name.text();
                if !text.is_empty() {
                    out.push(RawModuleSignal {
                        name: text,
                        kind_label: "sig",
                        suffix: "",
                        raw_width: format_lucid_width(sig.width()),
                    });
                }
            }
        } else if let Some(dff) = lucid_syntax::ast::DffDec::cast(child.clone()) {
            if let Some(name) = dff.name() {
                let text = name.text();
                if !text.is_empty() {
                    out.push(RawModuleSignal {
                        name: text,
                        kind_label: "dff",
                        suffix: ".q",
                        raw_width: format_lucid_width(dff.width()),
                    });
                }
            }
        } else if let Some(block) = lucid_syntax::ast::AssignBlock::cast(child) {
            collect_lucid_body_signals(block.syntax(), out);
        }
    }
}

fn extract_lucid_module_signals(text: &str, module_name: &str) -> Vec<RawModuleSignal> {
    let parsed = lucid_syntax::parse(text);
    let mut modules: Vec<(
        String,
        Option<lucid_syntax::ast::PortList>,
        Option<lucid_syntax::SyntaxNode>,
    )> = Vec::new();
    for item in parsed.tree().items() {
        match item {
            lucid_syntax::ast::Item::Module(module) => {
                if let Some(name) = module.name().map(|n| n.text())
                    && !name.is_empty()
                {
                    modules.push((
                        name,
                        module.port_list(),
                        module.body().map(|b| b.syntax().clone()),
                    ));
                }
            }
            lucid_syntax::ast::Item::HlsModule(module) => {
                if let Some(name) = module.name().map(|n| n.text())
                    && !name.is_empty()
                {
                    modules.push((
                        name,
                        module.port_list(),
                        module.body().map(|b| b.syntax().clone()),
                    ));
                }
            }
            lucid_syntax::ast::Item::Global(_) => {}
        }
    }
    let chosen = modules
        .iter()
        .find(|(name, _, _)| name == module_name)
        .or_else(|| modules.first());
    let Some((_, port_list, body)) = chosen else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(port_list) = port_list {
        collect_lucid_ports(port_list.clone(), &mut out);
    }
    if let Some(body) = body {
        collect_lucid_body_signals(body, &mut out);
    }
    out
}

fn collect_module_signal_leaves(
    items: &[RawModuleSignal],
    prefix: &str,
    hierarchy: &DesignHierarchy,
    seen: &mut HashSet<String>,
    out: &mut Vec<SignalTreeLeaf>,
) {
    for item in items {
        let local_name = format!("{}{}", item.name, item.suffix);
        let full_path = if prefix.is_empty() {
            local_name.clone()
        } else {
            format!("{prefix}.{local_name}")
        };
        let resolved_info = hierarchy.signal_info(prefix, &local_name);
        let resolved = hierarchy.resolved_signal_width(prefix, &local_name);
        let width_hint = match (resolved, item.raw_width.as_deref()) {
            (Some("[1]"), None) => None,
            (Some(w), _) => Some(w.to_owned()),
            (None, raw) => raw.map(str::to_owned),
        };
        let width_bits = resolved_info
            .and_then(|info| info.width_bits)
            .or_else(|| parse_width_hint_bits(width_hint.as_deref()));
        if seen.insert(full_path.clone()) {
            out.push(SignalTreeLeaf {
                local_name,
                full_path,
                kind_label: item.kind_label,
                width_hint,
                width_bits,
                unsupported_reason: None,
            });
        }
    }
}

fn collect_hierarchy_signal_leaves(
    items: &[alchitry_project::HierarchySignal],
    prefix: &str,
    seen: &mut HashSet<String>,
    out: &mut Vec<SignalTreeLeaf>,
) {
    for item in items {
        let full_path = if prefix.is_empty() {
            item.name.clone()
        } else {
            format!("{prefix}.{}", item.name)
        };
        if seen.insert(full_path.clone()) {
            out.push(SignalTreeLeaf {
                local_name: item.name.clone(),
                full_path,
                kind_label: item.kind_label,
                width_hint: item.width_label.clone(),
                width_bits: item.width_bits,
                unsupported_reason: None,
            });
        }
    }
}

fn collect_sv_fallback_signal_leaves(
    items: &[alchitry_project::SvSignalInfo],
    prefix: &str,
    seen: &mut HashSet<String>,
    out: &mut Vec<SignalTreeLeaf>,
) {
    for item in items {
        let full_path = if prefix.is_empty() {
            item.name.clone()
        } else {
            format!("{prefix}.{}", item.name)
        };
        if seen.insert(full_path.clone()) {
            out.push(SignalTreeLeaf {
                local_name: item.name.clone(),
                full_path,
                kind_label: item.kind.label(),
                width_hint: item.width_label.clone(),
                width_bits: item.width_bits,
                unsupported_reason: None,
            });
        }
    }
}

pub(super) fn count_tree_signals(node: &SignalTreeNode) -> usize {
    node.signals.len() + node.children.iter().map(count_tree_signals).sum::<usize>()
}

fn count_tree_probed(node: &SignalTreeNode, selected: &HashSet<String>) -> usize {
    let own = node
        .signals
        .iter()
        .filter(|s| selected.contains(&s.full_path))
        .count();
    own + node
        .children
        .iter()
        .map(|child| count_tree_probed(child, selected))
        .sum::<usize>()
}

fn tree_matches_filter(node: &SignalTreeNode, filter_lower: &str) -> bool {
    if filter_lower.is_empty() {
        return true;
    }
    node.signals.iter().any(|sig| {
        sig.full_path.to_ascii_lowercase().contains(filter_lower)
            || sig.local_name.to_ascii_lowercase().contains(filter_lower)
    }) || node
        .children
        .iter()
        .any(|child| tree_matches_filter(child, filter_lower))
}

pub(super) fn flatten_visible_signal_tree(
    node: &SignalTreeNode,
    depth: usize,
    filter_lower: &str,
    expanded_nodes: &HashSet<String>,
    selected_paths: &HashSet<String>,
    out: &mut Vec<VisibleSignalTreeRow>,
) {
    let filtering = !filter_lower.is_empty();
    if filtering && !tree_matches_filter(node, filter_lower) {
        return;
    }

    let expanded = filtering || expanded_nodes.contains(&node.node_id);
    out.push(VisibleSignalTreeRow::Module {
        node_id: node.node_id.clone(),
        instance_label: node.instance_label.clone(),
        module_name: node.module_name.clone(),
        depth,
        expanded,
        signal_count: node.signals.len(),
        child_count: node.children.len(),
        probed_count: count_tree_probed(node, selected_paths),
        unsupported_reason: node.unsupported_reason,
    });

    if !expanded {
        return;
    }

    for sig in &node.signals {
        if filtering
            && !sig.full_path.to_ascii_lowercase().contains(filter_lower)
            && !sig.local_name.to_ascii_lowercase().contains(filter_lower)
        {
            continue;
        }
        out.push(VisibleSignalTreeRow::Signal {
            local_name: sig.local_name.clone(),
            full_path: sig.full_path.clone(),
            kind_label: sig.kind_label,
            width_hint: sig.width_hint.clone(),
            depth,
            checked: selected_paths.contains(&sig.full_path),
            unsupported_reason: sig.unsupported_reason,
        });
    }

    for child in &node.children {
        flatten_visible_signal_tree(
            child,
            depth + 1,
            filter_lower,
            expanded_nodes,
            selected_paths,
            out,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, HashSet},
        path::PathBuf,
    };

    use alchitry_project::{FileRole, Language, Workspace};

    use super::{
        SignalTreeLeaf, SignalTreeNode, build_signal_tree, collect_clock_candidates,
        collect_module_signal_leaves, collect_reset_candidates, collect_signal_widths,
        extract_lucid_module_signals, is_active_low_reset_name, parse_width_hint_bits,
        validate_manual_probe_expr,
    };
    use crate::services::document::DocumentStore;

    #[test]
    fn parses_scalar_and_multidimensional_width_hints() {
        assert_eq!(parse_width_hint_bits(None), Some(1));
        assert_eq!(parse_width_hint_bits(Some("[1]")), Some(1));
        assert_eq!(parse_width_hint_bits(Some("[8]")), Some(8));
        assert_eq!(parse_width_hint_bits(Some("[4][8]")), Some(32));
        assert_eq!(parse_width_hint_bits(Some("[OUT_SIZE]")), None);
        assert_eq!(parse_width_hint_bits(Some("[4][WIDTH]")), None);
    }

    #[test]
    fn signal_tree_uses_resolved_widths_per_instance() {
        let child_src = r#"
module child #(
    OUT_SIZE = 4 : OUT_SIZE > 0
)(
    input clk,
    output out[OUT_SIZE]
) {
    .clk(clk) {
        dff cnt[OUT_SIZE]
    }
    always {
        cnt.d = cnt.q + 1
        out = cnt.q
    }
}
"#;
        let top_src = r#"
module top (
    input clk,
    output led[8]
) {
    .clk(clk) {
        child c8(#OUT_SIZE(8))
        child c1(#OUT_SIZE(1))
    }
    always {
        led = c8.out ^ {7b0, c1.out[0]}
    }
}
"#;
        let mut ws = Workspace::new_empty();
        ws.upsert_file("source/child.luc", child_src, FileRole::Source)
            .unwrap();
        ws.upsert_file("source/top.luc", top_src, FileRole::Source)
            .unwrap();
        ws.set_top(Some("top".to_owned()));

        let hierarchy = ws.design_hierarchy_with_resolved_widths();
        let raw_signals = extract_lucid_module_signals(child_src, "child");

        let mut seen_c8 = HashSet::new();
        let mut leaves_c8: Vec<SignalTreeLeaf> = Vec::new();
        collect_module_signal_leaves(&raw_signals, "c8", &hierarchy, &mut seen_c8, &mut leaves_c8);
        assert_eq!(
            leaves_c8
                .iter()
                .map(|l| (l.local_name.as_str(), l.width_hint.as_deref()))
                .collect::<Vec<_>>(),
            vec![("clk", None), ("out", Some("[8]")), ("cnt.q", Some("[8]")),]
        );

        let mut seen_c1 = HashSet::new();
        let mut leaves_c1: Vec<SignalTreeLeaf> = Vec::new();
        collect_module_signal_leaves(&raw_signals, "c1", &hierarchy, &mut seen_c1, &mut leaves_c1);
        assert_eq!(
            leaves_c1
                .iter()
                .map(|l| (l.local_name.as_str(), l.width_hint.as_deref()))
                .collect::<Vec<_>>(),
            vec![("clk", None), ("out", Some("[1]")), ("cnt.q", Some("[1]")),]
        );
    }

    #[test]
    fn signal_tree_and_clock_picker_support_systemverilog_and_mixed_nesting() {
        let leaf_luc = r#"
module leaf_luc #(
    W = 6 : W > 0
)(
    input clk,
    output val[W]
) {
    .clk(clk) {
        dff acc[W]
    }
    always {
        acc.d = acc.q + 1
        val = acc.q
    }
}
"#;
        let sub_sv = r#"
module sub_sv #(
    parameter int W = 6
) (
    input  logic         clk,
    output logic [W-1:0] y
);
    typedef struct packed {
        logic [3:0] hdr;
        logic [7:0] data;
    } pkt_t;
    pkt_t cur_pkt;
    logic div_clk;
    logic [7:0] mem [0:3];
    leaf_luc #(.W(W)) u_leaf (.clk(clk), .val(y));
    always_ff @(posedge clk) begin
        div_clk <= ~div_clk;
        cur_pkt.hdr <= y[3:0];
        cur_pkt.data <= {2'b0, y};
        mem[0] <= cur_pkt.data;
    end
endmodule
"#;
        let top_sv = r#"
module top_sv (
    input  logic       sys_clk,
    output logic [7:0] led
);
    logic [5:0] sub_y;
    sub_sv #(.W(6)) u_sub (.clk(sys_clk), .y(sub_y));
    assign led = {2'b0, sub_y};
endmodule
"#;

        let mut ws = Workspace::new_empty();
        let mut docs = DocumentStore::default();
        for (path, text, lang) in [
            ("source/leaf_luc.luc", leaf_luc, Language::Lucid),
            ("source/sub_sv.sv", sub_sv, Language::SystemVerilog),
            ("source/top_sv.sv", top_sv, Language::SystemVerilog),
        ] {
            let id = ws.upsert_file(path, text, FileRole::Source).unwrap();
            docs.insert_for_test(
                id,
                PathBuf::from(path),
                text.to_owned(),
                lang,
                FileRole::Source,
                false,
            );
        }
        ws.set_top(Some("top_sv".to_owned()));

        let hierarchy = ws.design_hierarchy_with_resolved_widths();
        let root = hierarchy.root.as_ref().expect("root");
        let tree = build_signal_tree(root, "", 0, &docs, &hierarchy).expect("signal tree");

        let mut widths = HashMap::new();
        collect_signal_widths(&tree, &mut widths);
        assert_eq!(widths.get("sys_clk"), Some(&1));
        assert_eq!(widths.get("led"), Some(&8));
        assert_eq!(widths.get("u_sub.y"), Some(&6));
        assert_eq!(widths.get("u_sub.cur_pkt"), Some(&12));
        assert_eq!(widths.get("u_sub.cur_pkt.hdr"), Some(&4));
        assert_eq!(widths.get("u_sub.cur_pkt.data"), Some(&8));
        assert_eq!(widths.get("u_sub.div_clk"), Some(&1));
        assert_eq!(widths.get("u_sub.u_leaf.acc.q"), Some(&6));
        // Unpacked array must not appear in the probeable signal tree
        assert!(!widths.contains_key("u_sub.mem"));

        let clocks = collect_clock_candidates(&tree);
        let clock_paths: Vec<&str> = clocks.iter().map(|c| c.full_path.as_str()).collect();
        assert!(clock_paths.contains(&"sys_clk"), "{clock_paths:?}");
        assert!(clock_paths.contains(&"u_sub.div_clk"), "{clock_paths:?}");
        assert!(!clock_paths.contains(&"led"), "{clock_paths:?}");
        assert!(!clock_paths.contains(&"u_sub.cur_pkt"), "{clock_paths:?}");
    }

    #[test]
    fn annotates_unsupported_arrayed_and_generate_for_nodes_supports_deep_hierarchy_and_typedef_clocks()
     {
        // 1. Deep 8-level hierarchy (exceeds previous limit of 6) + arrayed & generate-for children.
        let mut sources: Vec<(String, String)> = Vec::new();
        sources.push((
            "source/lvl8.sv".to_owned(),
            "module lvl8(input logic clk, input logic rst, output logic y); assign y = clk ^ rst; endmodule\n".to_owned(),
        ));
        for level in (1..=7).rev() {
            let next = level + 1;
            sources.push((
                format!("source/lvl{level}.sv"),
                format!(
                    "module lvl{level}(input logic clk, input logic rst, output logic y);\n\
                     lvl{next} u_l{next} (.clk(clk), .rst(rst), .y(y));\n\
                     endmodule\n"
                ),
            ));
        }
        sources.push((
            "source/top_deep.sv".to_owned(),
            r#"module top_deep (
    input  logic clk,
    input  logic rst_n,
    output logic y
);
    logic rst;
    logic y_deep;
    logic y_arr [0:1];
    logic y_loop [0:1];

    assign rst = ~rst_n;
    lvl1 u_l1 (.clk(clk), .rst(rst), .y(y_deep));
    lvl8 u_arr [0:1] (.clk(clk), .rst(rst), .y(y_arr));
    for (genvar i = 0; i < 2; i = i + 1) begin : g_loop
        lvl8 u_loop (.clk(clk), .rst(rst), .y(y_loop[i]));
    end
    assign y = y_deep ^ y_arr[0] ^ y_loop[0];
endmodule
"#
            .to_owned(),
        ));

        let mut ws = Workspace::new_empty();
        let mut docs = DocumentStore::default();
        for (path, text) in &sources {
            let id = ws.upsert_file(path, text, FileRole::Source).unwrap();
            docs.insert_for_test(
                id,
                PathBuf::from(path),
                text.clone(),
                Language::SystemVerilog,
                FileRole::Source,
                false,
            );
        }
        ws.set_top(Some("top_deep".to_owned()));

        let hierarchy = ws.design_hierarchy_with_resolved_widths();
        let root = hierarchy.root.as_ref().expect("root");
        let tree = build_signal_tree(root, "", 0, &docs, &hierarchy).expect("signal tree");

        // Depth 8 leaf is present in the signal tree!
        let mut widths = HashMap::new();
        collect_signal_widths(&tree, &mut widths);
        assert_eq!(
            widths.get("u_l1.u_l2.u_l3.u_l4.u_l5.u_l6.u_l7.u_l8.y"),
            Some(&1),
            "expected 8-deep hierarchy signal to be indexed"
        );

        // Arrayed and generate-for subtrees are annotated as unsupported and excluded from
        // clock/reset candidate pickers.
        let arr_node = tree
            .children
            .iter()
            .find(|c| c.instance_label == "u_arr[0]")
            .expect("arrayed node present for inspection");
        assert!(arr_node.unsupported_reason.is_some());
        assert!(
            arr_node
                .signals
                .iter()
                .all(|s| s.unsupported_reason.is_some())
        );

        let loop_node = tree
            .children
            .iter()
            .find(|c| c.instance_label.starts_with("g_loop["))
            .expect("generate-for node present for inspection");
        assert!(loop_node.unsupported_reason.is_some());
        assert!(
            loop_node
                .children
                .iter()
                .all(|c| c.unsupported_reason.is_some())
        );

        let clocks = collect_clock_candidates(&tree);
        assert!(clocks.iter().any(|c| c.full_path == "clk"));
        assert!(!clocks.iter().any(|c| c.full_path.starts_with("u_arr[0]")));
        assert!(!clocks.iter().any(|c| c.full_path.starts_with("g_loop[")));

        // Active-high conditioned `rst` is detected; raw active-low board input `rst_n` is excluded.
        let resets = collect_reset_candidates(&tree);
        assert!(
            resets
                .iter()
                .any(|c| c.full_path == "rst" && c.likely_reset)
        );
        assert!(
            !resets.iter().any(|c| c.full_path == "rst_n"),
            "active-low rst_n must not be offered for the active-high debugger core reset"
        );
        assert!(!resets.iter().any(|c| c.full_path.starts_with("u_arr[0]")));

        // Manual probe expression validator accepts valid slices/fields (including dotted
        // index expressions like `arr[pkt.idx]`) and rejects syntax errors or paths targeting
        // unsupported arrayed / generate-for subtrees.
        assert!(validate_manual_probe_expr("y_deep", Some(&tree)).is_ok());
        assert!(validate_manual_probe_expr("bus[7:0]", Some(&tree)).is_ok());
        assert!(validate_manual_probe_expr("pkt.hdr[0 +: 4]", Some(&tree)).is_ok());
        assert!(validate_manual_probe_expr("arr[pkt.idx]", Some(&tree)).is_ok());
        assert!(validate_manual_probe_expr("arr[sub.idx + 1]", Some(&tree)).is_ok());
        assert!(validate_manual_probe_expr("bus[7:0", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("bad; expr", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("foo.[0]", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("foo[]", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("foo[0]bar", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("u_arr[0].y", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("u_arr[1].y", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("g_loop[0].u_loop.y", Some(&tree)).is_err());

        // Active-low reset helper matches token-bounded suffixes/prefixes without false positives.
        assert!(is_active_low_reset_name("rst_n"));
        assert!(is_active_low_reset_name("rst_n_i"));
        assert!(is_active_low_reset_name("rst_n_sync"));
        assert!(is_active_low_reset_name("rstn_in"));
        assert!(is_active_low_reset_name("sys_reset_b"));
        assert!(!is_active_low_reset_name("rst"));
        assert!(!is_active_low_reset_name("first_n"));
        assert!(!is_active_low_reset_name("burst_b"));

        // 2. Typedef'd unknown-width clock/reset candidates are still offered in CST fallback.
        let synthetic_tree = SignalTreeNode {
            node_id: String::new(),
            instance_label: "top".to_owned(),
            module_name: "top".to_owned(),
            unsupported_reason: None,
            signals: vec![
                SignalTreeLeaf {
                    local_name: "sys_clk".to_owned(),
                    full_path: "sys_clk".to_owned(),
                    kind_label: "in",
                    width_hint: Some("clk_t".to_owned()),
                    width_bits: None,
                    unsupported_reason: None,
                },
                SignalTreeLeaf {
                    local_name: "sys_rst".to_owned(),
                    full_path: "sys_rst".to_owned(),
                    kind_label: "in",
                    width_hint: Some("rst_t".to_owned()),
                    width_bits: None,
                    unsupported_reason: None,
                },
                SignalTreeLeaf {
                    local_name: "data_bus".to_owned(),
                    full_path: "data_bus".to_owned(),
                    kind_label: "in",
                    width_hint: Some("bus_t".to_owned()),
                    width_bits: None,
                    unsupported_reason: None,
                },
            ],
            children: Vec::new(),
        };
        let fallback_clocks = collect_clock_candidates(&synthetic_tree);
        assert_eq!(fallback_clocks.len(), 1);
        assert_eq!(fallback_clocks[0].full_path, "sys_clk");
        let fallback_resets = collect_reset_candidates(&synthetic_tree);
        assert_eq!(fallback_resets.len(), 1);
        assert_eq!(fallback_resets[0].full_path, "sys_rst");
    }
}
