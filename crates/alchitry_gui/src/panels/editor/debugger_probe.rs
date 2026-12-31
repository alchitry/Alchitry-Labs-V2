//! Resolves the hardware-debugger probe path(s) for a Lucid or SystemVerilog
//! signal under a right-click or cursor offset in a code editor.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use alchitry_diagnostics::FileId;
use alchitry_project::{
    DesignHierarchy, HierarchyNode, Language, SvLocalProbeKind, SvSignalKind,
    extract_sv_module_signals, resolve_sv_probe_at_offset,
};
use lucid_syntax::{
    SyntaxKind, SyntaxNode, SyntaxToken,
    ast::{self, AstNode as _},
};
use text_size::TextSize;

use crate::services::document::DocumentStore;

const MAX_HIERARCHY_DEPTH: usize = 32;

/// Concrete hierarchical debugger probe path(s) resolved from a signal in a
/// Lucid or SystemVerilog source editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DebuggerProbeTarget {
    /// Full hierarchical probe paths relative to the design top module in
    /// hierarchy traversal order. Contains 1 entry when unambiguous, or 2+
    /// entries when the enclosing module is instantiated multiple times.
    pub(crate) paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LocalProbeKind {
    /// Port, module-level signal/variable/net, or Lucid `dff` (already normalized to `name.q`).
    OwnSignal(String),
    /// Port of a child module instance referenced from the enclosing module.
    ChildPort { instance: String, port: String },
}

#[derive(Default)]
struct ModuleDecls {
    ports: HashSet<String>,
    sigs: HashSet<String>,
    dffs: HashSet<String>,
    instances: HashMap<String, String>,
}

/// Resolves the probeable hardware debugger signal(s) at byte `offset` inside a
/// Lucid or SystemVerilog document.
///
/// Returns `None` if `offset` does not point at a probeable signal, or if the
/// enclosing module is not instantiated anywhere under the active design top.
pub(crate) fn resolve_debugger_probe_target(
    file: FileId,
    text: &str,
    offset: usize,
    hierarchy: &DesignHierarchy,
    documents: &DocumentStore,
) -> Option<DebuggerProbeTarget> {
    let root = hierarchy.root.as_ref()?;
    let doc = documents.get(file);
    let language = doc.map(|d| d.language).unwrap_or(Language::Lucid);

    let (enclosing_module_name, local_kind, validate_sv_own_signal) = match language {
        Language::Lucid => {
            let parsed = lucid_syntax::parse(text);
            let token = identifier_token_at_offset(&parsed.syntax_node(), text, offset)?;
            let name_node = ast::Name::cast(token.parent()?)?;
            let (mod_name, decls) = find_enclosing_module_decls(&name_node)?;
            let kind = resolve_local_probe(&name_node, &decls)?;
            (mod_name, kind, false)
        }
        Language::SystemVerilog => {
            let path = doc
                .map(|d| d.path.as_path())
                .unwrap_or(Path::new("file.sv"));
            let (mod_name, sv_kind) = resolve_sv_local_probe(file, path, text, offset, hierarchy)?;
            let kind = match sv_kind {
                SvLocalProbeKind::OwnSignal(name) => LocalProbeKind::OwnSignal(name),
                SvLocalProbeKind::ChildPort { instance, port } => {
                    LocalProbeKind::ChildPort { instance, port }
                }
            };
            (mod_name, kind, true)
        }
        _ => return None,
    };

    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    collect_matching_instance_paths(
        root,
        "",
        0,
        file,
        &enclosing_module_name,
        &local_kind,
        validate_sv_own_signal,
        hierarchy,
        documents,
        &mut seen,
        &mut paths,
    );

    if paths.is_empty() {
        return None;
    }

    Some(DebuggerProbeTarget { paths })
}

fn clamp_char_boundary(text: &str, offset: usize) -> usize {
    let mut clamped = offset.min(text.len());
    while clamped > 0 && !text.is_char_boundary(clamped) {
        clamped -= 1;
    }
    clamped
}

/// Resolves an SV probe target using semantic `astli::sema::Sites` from the last
/// workspace analysis first (verified against the live buffer slice so unsaved
/// edits never produce stale hits), falling back to single-file CST parsing.
fn resolve_sv_local_probe(
    file: FileId,
    path: &Path,
    text: &str,
    offset: usize,
    hierarchy: &DesignHierarchy,
) -> Option<(String, SvLocalProbeKind)> {
    let clamped = clamp_char_boundary(text, offset);
    let pos = TextSize::from(clamped.min(u32::MAX as usize) as u32);

    if let Some(sites) = hierarchy.sv_probe_sites.get(&file) {
        let mut best: Option<&alchitry_project::SvProbeSite> = None;
        for site in sites {
            if site.range.start() <= pos && pos <= site.range.end() {
                // Prefer a site strictly starting at/before `pos < end` over a
                // trailing-edge match, mirroring `TokenAtOffset` behavior.
                let better = match best {
                    None => true,
                    Some(prev) => pos < site.range.end() && prev.range.end() == pos,
                };
                if better {
                    best = Some(site);
                }
            }
        }
        if let Some(site) = best {
            let start = usize::from(site.range.start());
            let end = usize::from(site.range.end());
            if let Some(slice) = text.get(start..end) {
                let expected = match &site.kind {
                    SvLocalProbeKind::OwnSignal(sig) => sig.as_str(),
                    SvLocalProbeKind::ChildPort { port, .. } => port.as_str(),
                };
                if slice.trim_start_matches('\\') == expected {
                    return Some((site.module_name.clone(), site.kind.clone()));
                }
            }
        }
    }

    let hit = resolve_sv_probe_at_offset(path, text, clamped)?;
    Some((hit.module_name, hit.kind))
}

fn is_identifier_kind(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID
    )
}

fn identifier_token_at_offset(
    syntax: &SyntaxNode,
    text: &str,
    offset: usize,
) -> Option<SyntaxToken> {
    let clamped = clamp_char_boundary(text, offset);
    let pos = TextSize::from(clamped.min(u32::MAX as usize) as u32);
    // `TokenAtOffset` yields `[left, right]` when sitting on a token boundary;
    // keeping the last matching identifier token prefers the token starting at
    // `offset` while still resolving clicks right at the trailing edge of a name.
    let mut found = None;
    for tok in syntax.token_at_offset(pos) {
        if is_identifier_kind(tok.kind()) {
            found = Some(tok);
        }
    }
    found
}

fn find_enclosing_module_decls(name_node: &ast::Name) -> Option<(String, ModuleDecls)> {
    for ancestor in name_node.syntax().ancestors() {
        if let Some(module) = ast::Module::cast(ancestor.clone()) {
            let name = module.name()?.text();
            if name.is_empty() {
                return None;
            }
            let mut decls = ModuleDecls::default();
            if let Some(port_list) = module.port_list() {
                collect_ports(&port_list, &mut decls);
            }
            if let Some(body) = module.body() {
                collect_body_decls(body.syntax(), &mut decls);
            }
            return Some((name, decls));
        }
        if let Some(module) = ast::HlsModule::cast(ancestor) {
            let name = module.name()?.text();
            if name.is_empty() {
                return None;
            }
            let mut decls = ModuleDecls::default();
            if let Some(port_list) = module.port_list() {
                collect_ports(&port_list, &mut decls);
            }
            if let Some(body) = module.body() {
                collect_body_decls(body.syntax(), &mut decls);
            }
            return Some((name, decls));
        }
    }
    None
}

fn collect_ports(port_list: &ast::PortList, decls: &mut ModuleDecls) {
    for port in port_list.ports() {
        if port.is_mem() {
            continue;
        }
        if let Some(name) = port.name().map(|n| n.text())
            && !name.is_empty()
        {
            decls.ports.insert(name);
        }
    }
}

fn collect_body_decls(syntax: &SyntaxNode, decls: &mut ModuleDecls) {
    for child in syntax.children() {
        if let Some(sig) = ast::SigDec::cast(child.clone()) {
            if let Some(name) = sig.name().map(|n| n.text())
                && !name.is_empty()
            {
                decls.sigs.insert(name);
            }
        } else if let Some(dff) = ast::DffDec::cast(child.clone()) {
            if let Some(name) = dff.name().map(|n| n.text())
                && !name.is_empty()
            {
                decls.dffs.insert(name);
            }
        } else if let Some(inst) = ast::ModuleInst::cast(child.clone()) {
            if let Some(mod_name) = inst.module_name().map(|n| n.text())
                && !mod_name.is_empty()
            {
                let inst_name = inst
                    .name()
                    .map(|n| n.text())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| mod_name.clone());
                decls.instances.insert(inst_name, mod_name);
            }
        } else if let Some(block) = ast::AssignBlock::cast(child) {
            collect_body_decls(block.syntax(), decls);
        }
    }
}

fn is_shadowed_by_always_local_sig(node: &SyntaxNode, name: &str) -> bool {
    let Some(always) = node.ancestors().find_map(ast::AlwaysBlock::cast) else {
        return false;
    };
    always.syntax().descendants().any(|desc| {
        ast::SigDec::cast(desc)
            .and_then(|sig| sig.name())
            .is_some_and(|sig_name| sig_name.text() == name)
    })
}

fn resolve_local_probe(name_node: &ast::Name, decls: &ModuleDecls) -> Option<LocalProbeKind> {
    let parent = name_node.syntax().parent()?;

    if let Some(port) = ast::PortDec::cast(parent.clone()) {
        if port.is_mem() || port.name().as_ref() != Some(name_node) {
            return None;
        }
        let text = name_node.text();
        return (!text.is_empty()).then_some(LocalProbeKind::OwnSignal(text));
    }

    if let Some(sig) = ast::SigDec::cast(parent.clone()) {
        if sig.name().as_ref() != Some(name_node) {
            return None;
        }
        // Always-local `sig` variables are mangled into `L_<name>` in SV and
        // are not exposed in `NameMap` or the Hardware Debugger signal tree.
        if sig
            .syntax()
            .ancestors()
            .any(|node| ast::AlwaysBlock::can_cast(node.kind()))
        {
            return None;
        }
        let text = name_node.text();
        return (!text.is_empty()).then_some(LocalProbeKind::OwnSignal(text));
    }

    if let Some(dff) = ast::DffDec::cast(parent.clone()) {
        if dff.name().as_ref() != Some(name_node) {
            return None;
        }
        let text = name_node.text();
        return (!text.is_empty()).then(|| LocalProbeKind::OwnSignal(format!("{text}.q")));
    }

    if let Some(sig_con) = ast::SigCon::cast(parent.clone()) {
        if sig_con.name().as_ref() != Some(name_node) {
            return None;
        }
        let inst_cons = sig_con.syntax().parent().and_then(ast::InstCons::cast)?;
        let inst = inst_cons
            .syntax()
            .parent()
            .and_then(ast::ModuleInst::cast)?;
        let inst_name = inst
            .name()
            .map(|n| n.text())
            .filter(|s| !s.is_empty())
            .or_else(|| inst.module_name().map(|n| n.text()))
            .filter(|s| !s.is_empty())?;
        let port = name_node.text();
        if port.is_empty() {
            return None;
        }
        return Some(LocalProbeKind::ChildPort {
            instance: inst_name,
            port,
        });
    }

    if let Some(signal) = ast::Signal::cast(parent) {
        let names: Vec<String> = signal.names().map(|n| n.text()).collect();
        let first = names.first()?.as_str();
        if first.is_empty() || is_shadowed_by_always_local_sig(signal.syntax(), first) {
            return None;
        }
        if decls.ports.contains(first) || decls.sigs.contains(first) {
            return Some(LocalProbeKind::OwnSignal(first.to_owned()));
        }
        if decls.dffs.contains(first) {
            return Some(LocalProbeKind::OwnSignal(format!("{first}.q")));
        }
        if decls.instances.contains_key(first)
            && let Some(port) = names.get(1)
            && !port.is_empty()
        {
            return Some(LocalProbeKind::ChildPort {
                instance: first.to_owned(),
                port: port.clone(),
            });
        }
        return None;
    }

    None
}

fn child_instance_segment(child: &HierarchyNode) -> String {
    if child.array_dims.is_empty() {
        child.instance_name.clone()
    } else {
        format!("{}[0]", child.instance_name)
    }
}

fn join_path(prefix: &str, suffix: &str) -> String {
    if prefix.is_empty() {
        suffix.to_owned()
    } else {
        format!("{prefix}.{suffix}")
    }
}

fn child_has_probeable_port(
    child: &HierarchyNode,
    child_prefix: &str,
    port_name: &str,
    hierarchy: &DesignHierarchy,
    documents: &DocumentStore,
) -> bool {
    if hierarchy.signal_info(child_prefix, port_name).is_some()
        || hierarchy
            .resolved_signal_width(child_prefix, port_name)
            .is_some()
    {
        return true;
    }
    let Some(def) = child.definition else {
        return false;
    };
    let Some(doc) = documents.get(def.file) else {
        return false;
    };
    match doc.language {
        Language::Lucid => {
            let parsed = lucid_syntax::parse(&doc.text);
            for item in parsed.tree().items() {
                let (mod_name, port_list) = match item {
                    ast::Item::Module(m) => (m.name().map(|n| n.text()), m.port_list()),
                    ast::Item::HlsModule(m) => (m.name().map(|n| n.text()), m.port_list()),
                    ast::Item::Global(_) => continue,
                };
                if mod_name.as_deref() == Some(child.module_name.as_str())
                    && let Some(ports) = port_list
                {
                    return ports
                        .ports()
                        .any(|p| !p.is_mem() && p.name().is_some_and(|n| n.text() == port_name));
                }
            }
            false
        }
        Language::SystemVerilog => {
            extract_sv_module_signals(&doc.path, &doc.text, &child.module_name)
                .into_iter()
                .any(|sig| {
                    matches!(
                        sig.kind,
                        SvSignalKind::Input | SvSignalKind::Output | SvSignalKind::InOut
                    ) && sig.name == port_name
                })
        }
        _ => false,
    }
}

/// Returns true when `node` represents a `generate for` loop block or arrayed instance
/// that `sv_adapter::plan_sv_instrumentation` cannot currently tap into.
fn is_unsupported_probe_container(node: &HierarchyNode) -> bool {
    if node.is_generate_block {
        node.instance_name.contains('[')
    } else {
        !node.array_dims.is_empty()
    }
}

/// Finds all child module instances named `target_instance` directly under `node`
/// or inside its active non-loop generate-block scopes, returning `(child_node, full_child_prefix)`.
fn find_child_instances_through_generate<'a>(
    node: &'a HierarchyNode,
    prefix: &str,
    target_instance: &str,
    out: &mut Vec<(&'a HierarchyNode, String)>,
) {
    for child in &node.children {
        if child.is_cycle || is_unsupported_probe_container(child) {
            continue;
        }
        let seg = child_instance_segment(child);
        let child_prefix = join_path(prefix, &seg);
        if child.is_generate_block {
            find_child_instances_through_generate(child, &child_prefix, target_instance, out);
        } else if child.instance_name == target_instance {
            out.push((child, child_prefix));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_matching_instance_paths(
    node: &HierarchyNode,
    prefix: &str,
    depth: usize,
    target_file: FileId,
    target_module: &str,
    local_kind: &LocalProbeKind,
    validate_sv_own_signal: bool,
    hierarchy: &DesignHierarchy,
    documents: &DocumentStore,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    if node.is_cycle || depth > MAX_HIERARCHY_DEPTH || is_unsupported_probe_container(node) {
        return;
    }

    let matches_module = !node.is_generate_block
        && node.module_name == target_module
        && node.definition.is_some_and(|def| def.file == target_file);

    if matches_module {
        match local_kind {
            LocalProbeKind::OwnSignal(sig) => {
                // When elaborated SV signal metadata is available for this concrete
                // instance, reject non-probeable targets (such as unpacked arrays)
                // that the single-file CST fallback may have accepted.
                let allowed = if validate_sv_own_signal
                    && let Some(elab_sigs) = hierarchy.instance_signals(prefix)
                {
                    elab_sigs.iter().any(|s| s.name == *sig)
                } else {
                    true
                };
                if allowed {
                    let full_path = join_path(prefix, sig);
                    if seen.insert(full_path.clone()) {
                        out.push(full_path);
                    }
                }
            }
            LocalProbeKind::ChildPort { instance, port } => {
                let mut matching_children = Vec::new();
                find_child_instances_through_generate(
                    node,
                    prefix,
                    instance,
                    &mut matching_children,
                );
                for (child, child_prefix) in matching_children {
                    if child_has_probeable_port(child, &child_prefix, port, hierarchy, documents) {
                        let full_path = join_path(&child_prefix, port);
                        if seen.insert(full_path.clone()) {
                            out.push(full_path);
                        }
                    }
                }
            }
        }
    }

    for child in &node.children {
        let seg = child_instance_segment(child);
        let next_prefix = join_path(prefix, &seg);
        collect_matching_instance_paths(
            child,
            &next_prefix,
            depth + 1,
            target_file,
            target_module,
            local_kind,
            validate_sv_own_signal,
            hierarchy,
            documents,
            seen,
            out,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_project::{FileRole, Workspace};

    use super::*;
    use crate::services::document::DocumentStore;

    struct Fixture {
        hierarchy: DesignHierarchy,
        documents: DocumentStore,
        files: HashMap<String, (FileId, String)>,
    }

    fn build_fixture(sources: &[(&str, &str)], top: &str) -> Fixture {
        let mut ws = Workspace::new_empty();
        let mut documents = DocumentStore::default();
        let mut files = HashMap::new();

        for &(rel_path, text) in sources {
            let file_id = ws
                .upsert_file(rel_path, text, FileRole::Source)
                .expect("upsert source");
            let language = if rel_path.ends_with(".sv") || rel_path.ends_with(".v") {
                Language::SystemVerilog
            } else if rel_path.ends_with(".svh") || rel_path.ends_with(".vh") {
                Language::SystemVerilogHeader
            } else {
                Language::Lucid
            };
            documents.insert_for_test(
                file_id,
                PathBuf::from(rel_path),
                text.to_owned(),
                language,
                FileRole::Source,
                false,
            );
            files.insert(rel_path.to_owned(), (file_id, text.to_owned()));
        }
        ws.set_top(Some(top.to_owned()));
        let hierarchy = ws.design_hierarchy_with_resolved_widths();
        Fixture {
            hierarchy,
            documents,
            files,
        }
    }

    fn resolve_at(
        fixture: &Fixture,
        file: &str,
        needle: &str,
        within: usize,
    ) -> Option<DebuggerProbeTarget> {
        let (file_id, text) = fixture.files.get(file).expect("fixture file");
        let pos = text.find(needle).expect("needle in fixture") + within;
        resolve_debugger_probe_target(*file_id, text, pos, &fixture.hierarchy, &fixture.documents)
    }

    #[test]
    fn resolves_top_level_ports_sigs_dffs_and_rejects_non_signals() {
        let top_src = r#"
module top (
    input clk,
    output led[8]
) {
    const LIMIT = 8
    enum State { IDLE, RUN }
    sig comb_val[8]
    .clk(clk) {
        dff ctr[8]
    }
    always {
        sig local_tmp[8] = ctr.q + LIMIT
        comb_val = local_tmp
        ctr.d = ctr.q + 1
        led[0] = comb_val[0]
        if (ctr.q == State.IDLE) {
            led = comb_val
        }
    }
}
"#;
        let fx = build_fixture(&[("source/top.luc", top_src)], "top");

        // Port declaration & usage (including bit slice)
        assert_eq!(
            resolve_at(&fx, "source/top.luc", "output led[8]", 8).map(|t| t.paths),
            Some(vec!["led".to_owned()])
        );
        assert_eq!(
            resolve_at(&fx, "source/top.luc", "led[0] = comb_val[0]", 1).map(|t| t.paths),
            Some(vec!["led".to_owned()])
        );

        // Module-level sig declaration & usage
        assert_eq!(
            resolve_at(&fx, "source/top.luc", "sig comb_val[8]", 5).map(|t| t.paths),
            Some(vec!["comb_val".to_owned()])
        );
        assert_eq!(
            resolve_at(&fx, "source/top.luc", "comb_val = local_tmp", 2).map(|t| t.paths),
            Some(vec!["comb_val".to_owned()])
        );

        // DFF declaration, .q usage, and .d usage all normalize to `ctr.q`
        assert_eq!(
            resolve_at(&fx, "source/top.luc", "dff ctr[8]", 5).map(|t| t.paths),
            Some(vec!["ctr.q".to_owned()])
        );
        assert_eq!(
            resolve_at(&fx, "source/top.luc", "ctr.d = ctr.q", 1).map(|t| t.paths),
            Some(vec!["ctr.q".to_owned()])
        );
        assert_eq!(
            resolve_at(&fx, "source/top.luc", "ctr.d = ctr.q", 4).map(|t| t.paths),
            Some(vec!["ctr.q".to_owned()])
        );
        assert_eq!(
            resolve_at(&fx, "source/top.luc", "ctr.d = ctr.q", 12).map(|t| t.paths),
            Some(vec!["ctr.q".to_owned()])
        );

        // Non-signals rejected: const, enum, always-local sig, module name, keyword
        assert!(resolve_at(&fx, "source/top.luc", "const LIMIT", 7).is_none());
        assert!(resolve_at(&fx, "source/top.luc", "+ LIMIT", 3).is_none());
        assert!(resolve_at(&fx, "source/top.luc", "State.IDLE", 1).is_none());
        assert!(resolve_at(&fx, "source/top.luc", "State.IDLE", 7).is_none());
        assert!(resolve_at(&fx, "source/top.luc", "sig local_tmp[8]", 6).is_none());
        assert!(resolve_at(&fx, "source/top.luc", "= local_tmp", 4).is_none());
        assert!(resolve_at(&fx, "source/top.luc", "module top", 8).is_none());
        assert!(resolve_at(&fx, "source/top.luc", "always {", 2).is_none());
    }

    #[test]
    fn resolves_single_and_multiple_instances_and_nested_hierarchies() {
        let leaf_src = r#"
module leaf (
    input clk,
    output out[8]
) {
    .clk(clk) {
        dff cnt[8]
    }
    always {
        cnt.d = cnt.q + 1
        out = cnt.q
    }
}
"#;
        let stage_src = r#"
module stage (
    input clk,
    output y[8]
) {
    .clk(clk) {
        leaf a
        leaf b
    }
    always {
        y = a.out ^ b.out
    }
}
"#;
        let solo_src = r#"
module solo (
    input clk,
    output z[8]
) {
    .clk(clk) {
        dff reg_z[8]
    }
    always {
        reg_z.d = reg_z.q + 1
        z = reg_z.q
    }
}
"#;
        let unused_src = r#"
module unused (
    input clk,
    output dead
) {
    always { dead = clk }
}
"#;
        let top_src = r#"
module top (
    input clk,
    output led[8]
) {
    .clk(clk) {
        stage s0
        stage s1
        solo u_solo(.z(led))
    }
    always {
        led = s0.y ^ s1.y ^ u_solo.z
    }
}
"#;
        let fx = build_fixture(
            &[
                ("source/leaf.luc", leaf_src),
                ("source/stage.luc", stage_src),
                ("source/solo.luc", solo_src),
                ("source/unused.luc", unused_src),
                ("source/top.luc", top_src),
            ],
            "top",
        );

        // Unambiguous single-instance submodule
        assert_eq!(
            resolve_at(&fx, "source/solo.luc", "dff reg_z[8]", 5).map(|t| t.paths),
            Some(vec!["u_solo.reg_z.q".to_owned()])
        );

        // Ambiguous diamond hierarchy (4 instances of `leaf`)
        assert_eq!(
            resolve_at(&fx, "source/leaf.luc", "dff cnt[8]", 5).map(|t| t.paths),
            Some(vec![
                "s0.a.cnt.q".to_owned(),
                "s0.b.cnt.q".to_owned(),
                "s1.a.cnt.q".to_owned(),
                "s1.b.cnt.q".to_owned(),
            ])
        );

        // Child port referenced inside `stage` (which is instantiated twice: s0, s1)
        assert_eq!(
            resolve_at(&fx, "source/stage.luc", "a.out ^ b.out", 3).map(|t| t.paths),
            Some(vec!["s0.a.out".to_owned(), "s1.a.out".to_owned()])
        );

        // Child port referenced inside `top` (unambiguous)
        assert_eq!(
            resolve_at(&fx, "source/top.luc", "s0.y ^ s1.y", 3).map(|t| t.paths),
            Some(vec!["s0.y".to_owned()])
        );

        // Port connection name on a module instantiation: `solo u_solo(.z(led))`
        assert_eq!(
            resolve_at(&fx, "source/top.luc", ".z(led)", 1).map(|t| t.paths),
            Some(vec!["u_solo.z".to_owned()])
        );
        // Value expression inside port connection resolves to enclosing module's `led`
        assert_eq!(
            resolve_at(&fx, "source/top.luc", ".z(led)", 4).map(|t| t.paths),
            Some(vec!["led".to_owned()])
        );

        // Unreferenced module returns None
        assert!(resolve_at(&fx, "source/unused.luc", "output dead", 8).is_none());

        // Bare module instance name in declaration returns None
        assert!(resolve_at(&fx, "source/top.luc", "stage s0", 7).is_none());
    }

    #[test]
    fn resolves_only_enclosing_module_when_file_has_multiple_modules() {
        let multi_src = r#"
module helper_a (
    input clk,
    output out
) {
    always { out = clk }
}

module helper_b (
    input clk,
    output out
) {
    always { out = ~clk }
}
"#;
        let top_src = r#"
module top (
    input clk,
    output led[2]
) {
    .clk(clk) {
        helper_a inst_a
        helper_b inst_b1
        helper_b inst_b2
    }
    always {
        led = c{inst_b2.out, inst_a.out ^ inst_b1.out}
    }
}
"#;
        let fx = build_fixture(
            &[("source/multi.luc", multi_src), ("source/top.luc", top_src)],
            "top",
        );

        assert_eq!(
            resolve_at(&fx, "source/multi.luc", "out = clk", 1).map(|t| t.paths),
            Some(vec!["inst_a.out".to_owned()])
        );
        assert_eq!(
            resolve_at(&fx, "source/multi.luc", "out = ~clk", 1).map(|t| t.paths),
            Some(vec!["inst_b1.out".to_owned(), "inst_b2.out".to_owned()])
        );
    }

    #[test]
    fn resolves_systemverilog_ports_regs_wires_child_ports_multi_instance_and_generate_blocks() {
        let leaf_luc = r#"
module leaf_luc (
    input clk,
    output val[8]
) {
    .clk(clk) {
        dff acc[8]
    }
    always {
        acc.d = acc.q + 1
        val = acc.q
    }
}
"#;
        let sub_sv = r#"
module sub_sv #(
    parameter int W = 8
) (
    input  logic         clk,
    output logic [W-1:0] y
);
    localparam int OFFSET = 2;
    logic [W-1:0] inner_reg;
    wire  [W-1:0] inner_wire;
    logic [7:0]   mem_arr [0:3];
    leaf_luc u_leaf (
        .clk(clk),
        .val(inner_wire)
    );
    always_ff @(posedge clk) begin : blk
        int loop_idx;
        loop_idx = OFFSET;
        inner_reg <= inner_wire + loop_idx[W-1:0];
        mem_arr[0] <= inner_reg;
    end
    assign y = inner_reg;
endmodule
"#;
        let top_sv = r#"
module top_sv #(
    parameter bit USE_GEN = 1
) (
    input  logic       clk,
    output logic [7:0] led
);
    logic [7:0] y_a;
    logic [7:0] y_b;
    sub_sv #(.W(8)) u_a (.clk(clk), .y(y_a));
    if (USE_GEN) begin : g_extra
        sub_sv #(.W(8)) u_b (.clk(clk), .y(y_b));
    end
    assign led = y_a ^ y_b;
endmodule
"#;
        let fx = build_fixture(
            &[
                ("source/leaf_luc.luc", leaf_luc),
                ("source/sub_sv.sv", sub_sv),
                ("source/top_sv.sv", top_sv),
            ],
            "top_sv",
        );

        // Top SV port & local logic signal
        assert_eq!(
            resolve_at(&fx, "source/top_sv.sv", "output logic [7:0] led", 20).map(|t| t.paths),
            Some(vec!["led".to_owned()])
        );
        assert_eq!(
            resolve_at(&fx, "source/top_sv.sv", "assign led = y_a ^ y_b", 14).map(|t| t.paths),
            Some(vec!["y_a".to_owned()])
        );

        // SV child port connection `.y(y_a)` on direct instance and inside generate block
        assert_eq!(
            resolve_at(&fx, "source/top_sv.sv", ".y(y_a)", 1).map(|t| t.paths),
            Some(vec!["u_a.y".to_owned()])
        );
        assert_eq!(
            resolve_at(&fx, "source/top_sv.sv", ".y(y_b)", 1).map(|t| t.paths),
            Some(vec!["g_extra.u_b.y".to_owned()])
        );

        // Multi-instance SV submodule signal returns both instances (including generate block path)
        assert_eq!(
            resolve_at(&fx, "source/sub_sv.sv", "inner_reg <= inner_wire", 2).map(|t| t.paths),
            Some(vec![
                "u_a.inner_reg".to_owned(),
                "g_extra.u_b.inner_reg".to_owned(),
            ])
        );

        // Cross-language SV -> Lucid child port connection `.val(inner_wire)`
        assert_eq!(
            resolve_at(&fx, "source/sub_sv.sv", ".val(inner_wire)", 2).map(|t| t.paths),
            Some(vec![
                "u_a.u_leaf.val".to_owned(),
                "g_extra.u_b.u_leaf.val".to_owned(),
            ])
        );

        // Inner Lucid DFF inside SV -> SV -> Lucid resolves across both instances
        assert_eq!(
            resolve_at(&fx, "source/leaf_luc.luc", "dff acc[8]", 5).map(|t| t.paths),
            Some(vec![
                "u_a.u_leaf.acc.q".to_owned(),
                "g_extra.u_b.u_leaf.acc.q".to_owned(),
            ])
        );

        // Non-probeable SV items rejected: parameter, localparam, block-local var, unpacked array
        assert!(resolve_at(&fx, "source/sub_sv.sv", "parameter int W", 14).is_none());
        assert!(resolve_at(&fx, "source/sub_sv.sv", "localparam int OFFSET", 16).is_none());
        assert!(resolve_at(&fx, "source/sub_sv.sv", "int loop_idx", 5).is_none());
        assert!(resolve_at(&fx, "source/sub_sv.sv", "mem_arr[0]", 2).is_none());
    }

    #[test]
    fn resolves_sv_packed_struct_fields_and_skips_arrayed_and_generate_for_instances() {
        let leaf_sv = r#"
module leaf_sv (
    input  logic       clk,
    output logic [7:0] out_val
);
    typedef struct packed {
        logic [3:0] hdr;
        logic [3:0] payload;
    } pkt_t;

    pkt_t cur_pkt;
    always_ff @(posedge clk) begin
        cur_pkt.hdr <= cur_pkt.payload;
        cur_pkt.payload <= cur_pkt.hdr + 4'd1;
    end
    assign out_val = {cur_pkt.hdr, cur_pkt.payload};
endmodule
"#;
        let top_sv = r#"
module top_sv (
    input  logic       clk,
    output logic [7:0] led
);
    logic [7:0] ok_val;
    logic [7:0] arr_val [0:1];
    logic [7:0] loop_val [0:1];

    leaf_sv u_ok (.clk(clk), .out_val(ok_val));
    leaf_sv u_arr [0:1] (.clk(clk), .out_val(arr_val));

    for (genvar i = 0; i < 2; i = i + 1) begin : g_loop
        leaf_sv u_loop (.clk(clk), .out_val(loop_val[i]));
    end

    assign led = ok_val ^ arr_val[0] ^ loop_val[0];
endmodule
"#;
        let fx = build_fixture(
            &[("source/leaf_sv.sv", leaf_sv), ("source/top_sv.sv", top_sv)],
            "top_sv",
        );

        // Clicking `.hdr` or `.payload` on packed struct resolves to the field path,
        // and ONLY includes the supported non-arrayed, non-loop instance `u_ok`!
        assert_eq!(
            resolve_at(&fx, "source/leaf_sv.sv", "cur_pkt.hdr <=", 8).map(|t| t.paths),
            Some(vec!["u_ok.cur_pkt.hdr".to_owned()])
        );
        assert_eq!(
            resolve_at(&fx, "source/leaf_sv.sv", "cur_pkt.payload;", 9).map(|t| t.paths),
            Some(vec!["u_ok.cur_pkt.payload".to_owned()])
        );
        // Clicking the whole struct still resolves to the struct itself under `u_ok` only.
        assert_eq!(
            resolve_at(&fx, "source/leaf_sv.sv", "cur_pkt.hdr <=", 2).map(|t| t.paths),
            Some(vec!["u_ok.cur_pkt".to_owned()])
        );
        // Clicking `.out_val` on arrayed or generate-for instances in top_sv returns None.
        assert!(resolve_at(&fx, "source/top_sv.sv", ".out_val(arr_val)", 2).is_none());
        assert!(resolve_at(&fx, "source/top_sv.sv", ".out_val(loop_val[i])", 2).is_none());
        assert_eq!(
            resolve_at(&fx, "source/top_sv.sv", ".out_val(ok_val)", 2).map(|t| t.paths),
            Some(vec!["u_ok.out_val".to_owned()])
        );
    }
}
