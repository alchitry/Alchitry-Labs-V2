use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use astli::{
    parse::SyntaxTree,
    syntax::{SyntaxElement, SyntaxKind, SyntaxNode},
};
use text_size::TextSize;

use crate::SvElaborationSession;
use crate::syntax_util::{first_ident, first_ident_descendant};

use super::{
    SvCompletionContext, SvCompletionItem, SvCompletionKind,
    index::{InterfaceInfo, LocalEntry, StructField, WorkspaceSvIndex},
};

#[derive(Default)]
pub(super) struct EnclosingScope {
    pub(super) enclosing_unit: Option<String>,
    pub(super) enclosing_unit_node: Option<SyntaxNode>,
    pub(super) locals: Vec<LocalEntry>,
    pub(super) imports: Vec<(String, Option<String>)>,
    pub(super) typedef_fields: HashMap<String, Vec<StructField>>,
    pub(super) typedef_aliases: HashMap<String, String>,
}

pub(super) fn resolve_member_completions(
    chain: &[(String, usize)],
    scope: &EnclosingScope,
    ctx: &SvCompletionContext<'_>,
    index: &WorkspaceSvIndex,
    session: Option<&SvElaborationSession>,
    cursor: usize,
) -> Vec<SvCompletionItem> {
    // 1. Prefer `astli`'s semantic `Design`/`Elaboration` resolver when the active buffer
    //    matches the elaboration session so typedef chains, parameterized/nested structs,
    //    cross-package types, array rank checks, and interface modports share one truth.
    if let Some(session) = session
        && session.matches_source(ctx.file, ctx.text)
        && let Some(members) = session.completion_member_chain(
            ctx.file,
            scope.enclosing_unit.as_deref(),
            scope.enclosing_unit_node.as_ref(),
            chain,
            cursor,
        )
    {
        return members
            .into_iter()
            .map(|m| SvCompletionItem {
                label: m.name,
                kind: m.kind,
                detail: m.detail,
                insert_text: None,
            })
            .collect();
    }

    let Some(((first, first_indices), rest)) = chain.split_first() else {
        return Vec::new();
    };

    // 2. Direct interface name (e.g. `bus_if.` in a module port list -> modports!).
    if rest.is_empty()
        && *first_indices == 0
        && let Some(iface) = index.interfaces.get(first)
    {
        return iface
            .modports
            .keys()
            .map(|mp| SvCompletionItem {
                label: mp.clone(),
                kind: SvCompletionKind::Port,
                detail: Some(format!("modport of {first}")),
                insert_text: None,
            })
            .collect();
    }

    // 3. Look up `first` in the enclosing scope (reverse order so non-ANSI port declarations
    //    and inner shadowed declarations take precedence over outer/untyped entries).
    let Some(local) = scope.locals.iter().rev().find(|entry| entry.name == *first) else {
        return Vec::new();
    };

    // 3a. Submodule / interface instance (`u0.` -> ports or interface members).
    if local.kind == SvCompletionKind::Instance
        && let Some(target) = &local.type_name
    {
        if *first_indices < local.array_dims {
            return Vec::new();
        }
        if rest.is_empty() {
            if let Some(iface) = index.interfaces.get(target) {
                return interface_member_completions(iface, None);
            }
            return module_member_completions(ctx, target);
        }
        return Vec::new();
    }

    // 3b. Interface port (`bus.` where `bus_if.master bus` or `bus_if bus`).
    if let Some(type_name) = &local.type_name {
        let (base_iface, modport) = match type_name.split_once('.') {
            Some((i, mp)) => (i, Some(mp)),
            None => (type_name.as_str(), None),
        };
        if let Some(iface) = index.interfaces.get(base_iface) {
            if *first_indices < local.array_dims {
                return Vec::new();
            }
            if rest.is_empty() {
                return interface_member_completions(iface, modport);
            }
            // Nested member inside an interface signal (e.g. `bus.pkt.`), respecting modport visibility.
            if let Some(mp) = modport
                && let Some(allowed) = iface.modports.get(mp)
                && !allowed.iter().any(|name| name == &rest[0].0)
            {
                return Vec::new();
            }
            if let Some(sig) = iface.members.iter().find(|m| m.name == rest[0].0) {
                return resolve_fields_chain(sig, rest[0].1, &rest[1..], scope, index);
            }
            return Vec::new();
        }
    }

    // 3c. Struct / union typed variable or port (including nested `a.b.` chains).
    resolve_fields_chain(local, *first_indices, rest, scope, index)
}

fn resolve_fields_chain(
    entry: &LocalEntry,
    root_indices: usize,
    rest: &[(String, usize)],
    scope: &EnclosingScope,
    index: &WorkspaceSvIndex,
) -> Vec<SvCompletionItem> {
    if root_indices < entry.array_dims {
        return Vec::new();
    }
    let (mut fields, mut owner_pkg): (Vec<StructField>, Option<String>) =
        if !entry.inline_fields.is_empty() {
            (entry.inline_fields.clone(), None)
        } else if let Some(ty) = &entry.type_name {
            lookup_struct_fields(ty, None, scope, index)
        } else {
            (Vec::new(), None)
        };

    for (segment, seg_indices) in rest {
        let Some((_, field_ty, field_dims)) = fields.iter().find(|(fname, _, _)| fname == segment)
        else {
            return Vec::new();
        };
        if *seg_indices < *field_dims {
            return Vec::new();
        }
        let next_ty = field_ty.clone();
        let (next_fields, next_pkg) =
            lookup_struct_fields(&next_ty, owner_pkg.as_deref(), scope, index);
        fields = next_fields;
        owner_pkg = next_pkg;
    }

    fields
        .into_iter()
        .map(|(fname, fty, _)| SvCompletionItem {
            label: fname,
            kind: SvCompletionKind::Field,
            detail: (!fty.is_empty()).then_some(fty),
            insert_text: None,
        })
        .collect()
}

fn lookup_struct_fields(
    type_name: &str,
    owner_pkg: Option<&str>,
    scope: &EnclosingScope,
    index: &WorkspaceSvIndex,
) -> (Vec<StructField>, Option<String>) {
    let mut cur = type_name.trim().to_owned();
    let mut cur_pkg = owner_pkg.map(str::to_owned);
    let mut visited = HashSet::new();
    for _ in 0..8 {
        if !visited.insert((cur.clone(), cur_pkg.clone())) {
            break;
        }
        // 1. If we're traversing a field defined inside a package `cur_pkg`, check that
        //    package's own typedefs first for unqualified field types.
        if !cur.contains("::")
            && let Some(pkg) = cur_pkg.as_deref()
        {
            let qualified = format!("{pkg}::{cur}");
            if let Some(fields) = index.typedef_fields.get(&qualified) {
                return (fields.clone(), Some(pkg.to_owned()));
            }
            if let Some(alias) = index.typedef_aliases.get(&qualified) {
                cur = if alias.contains("::") {
                    alias.clone()
                } else {
                    format!("{pkg}::{alias}")
                };
                continue;
            }
        }
        // 2. Local typedef in enclosing scope always wins over imports/globals.
        if let Some(fields) = scope.typedef_fields.get(&cur) {
            return (fields.clone(), None);
        }
        // 3. For unqualified names, check explicitly imported and wildcard-imported packages.
        if !cur.contains("::") {
            for (pkg, imported) in &scope.imports {
                if imported.as_deref().is_none_or(|item| item == cur) {
                    let qualified = format!("{pkg}::{cur}");
                    if let Some(fields) = index.typedef_fields.get(&qualified) {
                        return (fields.clone(), Some(pkg.clone()));
                    }
                }
            }
        }
        // 4. Exact match in workspace index (`pkg::type_t` or compilation-unit typedef).
        if let Some(fields) = index.typedef_fields.get(&cur) {
            let pkg = cur.split_once("::").map(|(p, _)| p.to_owned());
            return (fields.clone(), pkg);
        }
        // 5. Resolve typedef aliases (local -> imported package -> workspace index).
        if let Some(alias) = scope.typedef_aliases.get(&cur) {
            cur = alias.clone();
            cur_pkg = None;
            continue;
        }
        if !cur.contains("::") {
            let imported_alias = scope.imports.iter().find_map(|(pkg, imported)| {
                if imported.as_deref().is_none_or(|item| item == cur) {
                    let qualified = format!("{pkg}::{cur}");
                    index.typedef_aliases.get(&qualified).map(|target| {
                        let next = if target.contains("::") {
                            target.clone()
                        } else {
                            format!("{pkg}::{target}")
                        };
                        (next, Some(pkg.clone()))
                    })
                } else {
                    None
                }
            });
            if let Some((alias, pkg)) = imported_alias {
                cur = alias;
                cur_pkg = pkg;
                continue;
            }
        }
        if let Some(alias) = index.typedef_aliases.get(&cur) {
            if let Some((pkg, _)) = cur.split_once("::") {
                cur_pkg = Some(pkg.to_owned());
                cur = if alias.contains("::") {
                    alias.clone()
                } else {
                    format!("{pkg}::{alias}")
                };
            } else {
                cur = alias.clone();
                cur_pkg = None;
            }
            continue;
        }
        break;
    }
    (Vec::new(), None)
}

fn interface_member_completions(
    iface: &InterfaceInfo,
    modport: Option<&str>,
) -> Vec<SvCompletionItem> {
    let allowed: Option<HashSet<&str>> = modport.and_then(|mp| {
        iface
            .modports
            .get(mp)
            .map(|names| names.iter().map(String::as_str).collect())
    });
    let mut items = Vec::new();
    for member in &iface.members {
        if let Some(allowed) = &allowed
            && !allowed.contains(member.name.as_str())
        {
            continue;
        }
        items.push(SvCompletionItem {
            label: member.name.clone(),
            kind: member.kind,
            detail: member.detail.clone(),
            insert_text: None,
        });
    }
    if modport.is_none() {
        for mp in iface.modports.keys() {
            items.push(SvCompletionItem {
                label: mp.clone(),
                kind: SvCompletionKind::Port,
                detail: Some("modport".to_owned()),
                insert_text: None,
            });
        }
    }
    items
}

fn module_member_completions(
    ctx: &SvCompletionContext<'_>,
    target_module: &str,
) -> Vec<SvCompletionItem> {
    let mut items = Vec::new();
    if let Some(module) = ctx.modules.iter().find(|m| m.name == target_module) {
        for port in &module.ports {
            items.push(SvCompletionItem {
                label: port.name.clone(),
                kind: SvCompletionKind::Port,
                detail: Some(format!("port of {target_module}")),
                insert_text: None,
            });
        }
        for iface in &module.interface_ports {
            items.push(SvCompletionItem {
                label: iface.name.clone(),
                kind: SvCompletionKind::Port,
                detail: Some(format!("interface port of {target_module}")),
                insert_text: None,
            });
        }
    } else if let Some(ext) = ctx
        .external_modules
        .iter()
        .find(|m| m.name == target_module)
    {
        for (name, dir, _) in &ext.ports {
            items.push(SvCompletionItem {
                label: name.clone(),
                kind: SvCompletionKind::Port,
                detail: Some(format!("{dir} port of {target_module}")),
                insert_text: None,
            });
        }
    }
    items
}

/// Parses `text` with `astli::parse::SyntaxTree` and extracts ONLY symbols visible inside
/// the design unit and nested procedural/generate/subroutine blocks enclosing `cursor`.
pub(super) fn collect_enclosing_scope(text: &str, cursor: usize) -> EnclosingScope {
    let tree = SyntaxTree::parse(PathBuf::from("__completion.sv"), text.to_owned());
    let root = tree.root();
    let cursor_pos = TextSize::from(cursor.min(u32::MAX as usize) as u32);

    let mut scope = EnclosingScope::default();

    // Always include compilation-unit items (top-level imports, typedefs, params).
    for item in root.children() {
        match item.kind() {
            SyntaxKind::IMPORT_DECL => collect_import_decl(&item, &mut scope.imports),
            SyntaxKind::TYPEDEF => collect_typedef(
                &item,
                None,
                &mut scope.locals,
                &mut scope.typedef_fields,
                &mut scope.typedef_aliases,
            ),
            SyntaxKind::PARAM_DECL => {
                let _ = collect_param_decl(&item, None, &mut scope.locals);
            }
            _ => {}
        }
    }

    // Find the enclosing design unit (`MODULE_DECL`, `INTERFACE_DECL`, `PACKAGE_DECL`, `CLASS_DECL`, `PROGRAM_DECL`).
    let enclosing_unit = root.children().find(|child| {
        matches!(
            child.kind(),
            SyntaxKind::MODULE_DECL
                | SyntaxKind::INTERFACE_DECL
                | SyntaxKind::PACKAGE_DECL
                | SyntaxKind::CLASS_DECL
                | SyntaxKind::PROGRAM_DECL
        ) && child.text_range().start() <= cursor_pos
            && cursor_pos <= child.text_range().end()
    });

    if let Some(unit) = enclosing_unit {
        scope.enclosing_unit = unit_name(&unit);
        scope.enclosing_unit_node = Some(unit.clone());
        collect_scope_node(&unit, cursor_pos, &mut scope);
    }

    scope
}

fn collect_scope_node(node: &SyntaxNode, cursor: TextSize, scope: &mut EnclosingScope) {
    for child in node.children() {
        match child.kind() {
            SyntaxKind::PARAM_PORT_LIST => {
                let mut sticky_local = false;
                for p in child
                    .children()
                    .filter(|n| n.kind() == SyntaxKind::PARAM_DECL)
                {
                    sticky_local = collect_param_decl(&p, Some(sticky_local), &mut scope.locals);
                }
            }
            SyntaxKind::PORT_LIST => {
                for p in child.children().filter(|n| n.kind() == SyntaxKind::PORT) {
                    collect_port_node(&p, &mut scope.locals);
                }
            }
            SyntaxKind::PORT_DECL => collect_port_decl(&child, &mut scope.locals),
            SyntaxKind::PARAM_DECL => {
                let _ = collect_param_decl(&child, None, &mut scope.locals);
            }
            SyntaxKind::VAR_DECL => collect_var_decl(&child, &mut scope.locals),
            SyntaxKind::TYPEDEF => collect_typedef(
                &child,
                None,
                &mut scope.locals,
                &mut scope.typedef_fields,
                &mut scope.typedef_aliases,
            ),
            SyntaxKind::IMPORT_DECL => collect_import_decl(&child, &mut scope.imports),
            SyntaxKind::INSTANTIATION => collect_instantiation(&child, &mut scope.locals),
            SyntaxKind::FUNCTION_DECL => {
                if let Some(name) = subroutine_name(&child) {
                    scope.locals.push(LocalEntry {
                        name,
                        kind: SvCompletionKind::Function,
                        detail: Some("Function".to_owned()),
                        type_name: None,
                        inline_fields: Vec::new(),
                        array_dims: 0,
                    });
                }
                if child.text_range().start() <= cursor && cursor <= child.text_range().end() {
                    collect_scope_node(&child, cursor, scope);
                }
            }
            SyntaxKind::TASK_DECL => {
                if let Some(name) = subroutine_name(&child) {
                    scope.locals.push(LocalEntry {
                        name,
                        kind: SvCompletionKind::Function,
                        detail: Some("Task".to_owned()),
                        type_name: None,
                        inline_fields: Vec::new(),
                        array_dims: 0,
                    });
                }
                if child.text_range().start() <= cursor && cursor <= child.text_range().end() {
                    collect_scope_node(&child, cursor, scope);
                }
            }
            SyntaxKind::MODPORT_DECL => {
                for mp in child.children().filter(|n| n.kind() == SyntaxKind::MODPORT) {
                    if let Some(name) = first_ident(&mp) {
                        scope.locals.push(LocalEntry {
                            name,
                            kind: SvCompletionKind::Port,
                            detail: Some("Modport".to_owned()),
                            type_name: None,
                            inline_fields: Vec::new(),
                            array_dims: 0,
                        });
                    }
                }
            }
            // Descend into enclosing blocks (`PROCEDURAL_BLOCK`, `BLOCK`, `GENERATE_REGION`, `FOR_STMT`, `IF_STMT`, etc.).
            _ if child.text_range().start() <= cursor && cursor <= child.text_range().end() => {
                collect_scope_node(&child, cursor, scope);
            }
            _ => {}
        }
    }
}

fn collect_import_decl(node: &SyntaxNode, out: &mut Vec<(String, Option<String>)>) {
    let tokens: Vec<_> = node
        .descendants_with_tokens()
        .filter_map(|el| match el {
            SyntaxElement::Token(tok) if !tok.kind().is_trivia() => Some(tok),
            _ => None,
        })
        .collect();
    let mut i = 0;
    while i + 2 < tokens.len() {
        if tokens[i + 1].kind() == SyntaxKind::COLON_COLON
            && matches!(
                tokens[i].kind(),
                SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT
            )
        {
            let pkg = tokens[i].text().trim().to_owned();
            let item = match tokens[i + 2].kind() {
                SyntaxKind::STAR => None,
                SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT => {
                    Some(tokens[i + 2].text().trim().to_owned())
                }
                _ => {
                    i += 1;
                    continue;
                }
            };
            out.push((pkg, item));
            i += 3;
        } else {
            i += 1;
        }
    }
}

pub(super) fn collect_typedef(
    node: &SyntaxNode,
    pkg_prefix: Option<&str>,
    locals: &mut Vec<LocalEntry>,
    typedef_fields: &mut HashMap<String, Vec<StructField>>,
    typedef_aliases: &mut HashMap<String, String>,
) {
    let name = node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
        .last()
        .and_then(|decl| first_ident(&decl))
        .or_else(|| crate::syntax_util::last_ident(node));
    let Some(name) = name else {
        return;
    };

    if let Some(st) = node
        .descendants()
        .find(|n| matches!(n.kind(), SyntaxKind::STRUCT_TYPE | SyntaxKind::UNION_TYPE))
    {
        let fields = extract_struct_fields(&st);
        let key = match pkg_prefix {
            Some(pkg) => format!("{pkg}::{name}"),
            None => name.clone(),
        };
        typedef_fields.insert(key, fields);
        locals.push(LocalEntry {
            name,
            kind: SvCompletionKind::Struct,
            detail: Some(if st.kind() == SyntaxKind::STRUCT_TYPE {
                "Struct typedef".to_owned()
            } else {
                "Union typedef".to_owned()
            }),
            type_name: None,
            inline_fields: Vec::new(),
            array_dims: 0,
        });
        return;
    }

    if let Some(en) = node
        .descendants()
        .find(|n| n.kind() == SyntaxKind::ENUM_TYPE)
    {
        for variant in en
            .children()
            .filter(|n| n.kind() == SyntaxKind::ENUM_VARIANT)
        {
            if let Some(vname) = first_ident(&variant) {
                locals.push(LocalEntry {
                    name: vname,
                    kind: SvCompletionKind::EnumMember,
                    detail: Some(format!("enum {name}")),
                    type_name: None,
                    inline_fields: Vec::new(),
                    array_dims: 0,
                });
            }
        }
        locals.push(LocalEntry {
            name,
            kind: SvCompletionKind::Enum,
            detail: Some("Enum typedef".to_owned()),
            type_name: None,
            inline_fields: Vec::new(),
            array_dims: 0,
        });
        return;
    }

    if let Some(type_ref) = node.children().find(|n| n.kind() == SyntaxKind::TYPE_REF)
        && let Some(target_ty) = extract_named_type(&type_ref)
    {
        let key = match pkg_prefix {
            Some(pkg) => format!("{pkg}::{name}"),
            None => name.clone(),
        };
        typedef_aliases.insert(key, target_ty);
    }

    locals.push(LocalEntry {
        name,
        kind: SvCompletionKind::Typedef,
        detail: Some("Typedef".to_owned()),
        type_name: None,
        inline_fields: Vec::new(),
        array_dims: 0,
    });
}

fn count_direct_dims(node: &SyntaxNode) -> usize {
    node.children()
        .filter(|n| n.kind() == SyntaxKind::DIMENSION)
        .count()
}

fn count_aggregate_type_dims(node: &SyntaxNode) -> usize {
    let mut dims = 0usize;
    let mut has_named_or_struct = false;
    for child in node.children() {
        match child.kind() {
            SyntaxKind::TYPE_REF | SyntaxKind::STRUCT_TYPE | SyntaxKind::UNION_TYPE => {
                has_named_or_struct = true;
                dims += count_direct_dims(&child);
            }
            _ => {}
        }
    }
    if has_named_or_struct {
        dims += count_direct_dims(node);
    }
    dims
}

fn extract_struct_fields(struct_node: &SyntaxNode) -> Vec<StructField> {
    let mut fields = Vec::new();
    for member in struct_node
        .children()
        .filter(|n| n.kind() == SyntaxKind::STRUCT_MEMBER)
    {
        let ty_name = member
            .children()
            .find(|n| n.kind() == SyntaxKind::TYPE_REF)
            .and_then(|tr| extract_named_type(&tr))
            .unwrap_or_else(|| compact_type_prefix(&member));
        let base_dims = count_aggregate_type_dims(&member);
        for decl in member
            .children()
            .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
        {
            if let Some(fname) = first_ident(&decl) {
                let dims = base_dims + count_direct_dims(&decl);
                fields.push((fname, ty_name.clone(), dims));
            }
        }
    }
    fields
}

fn resolve_param_is_local(node: &SyntaxNode, sticky_local: Option<bool>) -> bool {
    let mut keyword = None;
    for el in node.children_with_tokens() {
        if let SyntaxElement::Token(tok) = el
            && matches!(
                tok.kind(),
                SyntaxKind::LOCALPARAM_KW | SyntaxKind::PARAMETER_KW | SyntaxKind::SPECPARAM_KW
            )
        {
            keyword = Some(tok.kind());
        }
    }
    match keyword {
        Some(SyntaxKind::LOCALPARAM_KW | SyntaxKind::SPECPARAM_KW) => true,
        Some(SyntaxKind::PARAMETER_KW) => false,
        _ => sticky_local.unwrap_or(false),
    }
}

pub(super) fn collect_param_decl(
    node: &SyntaxNode,
    sticky_local: Option<bool>,
    locals: &mut Vec<LocalEntry>,
) -> bool {
    let is_local = resolve_param_is_local(node, sticky_local);
    let kind = if is_local {
        SvCompletionKind::Constant
    } else {
        SvCompletionKind::Param
    };
    let detail = if is_local {
        "Localparam".to_owned()
    } else {
        "Parameter".to_owned()
    };
    for decl in node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
    {
        if let Some(name) = first_ident(&decl) {
            locals.push(LocalEntry {
                name,
                kind,
                detail: Some(detail.clone()),
                type_name: None,
                inline_fields: Vec::new(),
                array_dims: 0,
            });
        }
    }
    is_local
}

pub(super) fn collect_param_names(
    node: &SyntaxNode,
    sticky_local: bool,
    out: &mut Vec<(String, Option<String>)>,
) -> bool {
    let is_local = resolve_param_is_local(node, Some(sticky_local));
    if is_local {
        return true;
    }
    for decl in node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
    {
        if let Some(name) = first_ident(&decl) {
            out.push((name, None));
        }
    }
    false
}

pub(super) fn collect_port_node(node: &SyntaxNode, locals: &mut Vec<LocalEntry>) {
    let type_ref = node.children().find(|n| n.kind() == SyntaxKind::TYPE_REF);
    let type_name = type_ref
        .as_ref()
        .and_then(extract_named_type)
        .or_else(|| extract_interface_port_from_port(node));
    let inline_fields = node
        .descendants()
        .find(|n| matches!(n.kind(), SyntaxKind::STRUCT_TYPE | SyntaxKind::UNION_TYPE))
        .map(|st| extract_struct_fields(&st))
        .unwrap_or_default();
    let base_dims = count_aggregate_type_dims(node);

    let mut found_decl = false;
    for decl in node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
    {
        if let Some(name) = first_ident(&decl) {
            found_decl = true;
            locals.push(LocalEntry {
                name,
                kind: SvCompletionKind::Port,
                detail: Some(compact_type_prefix(node)),
                type_name: type_name.clone(),
                inline_fields: inline_fields.clone(),
                array_dims: base_dims + count_direct_dims(&decl),
            });
        }
    }
    if !found_decl && let Some(name) = crate::syntax_util::last_ident(node) {
        locals.push(LocalEntry {
            name,
            kind: SvCompletionKind::Port,
            detail: type_name
                .as_ref()
                .map(|t| format!("port ({t})"))
                .or_else(|| Some("Port".to_owned())),
            type_name,
            inline_fields,
            array_dims: count_direct_dims(node),
        });
    }
}

fn extract_interface_port_from_port(port: &SyntaxNode) -> Option<String> {
    // Pattern: `iface_name [. modport_name] port_name`
    let sig: Vec<_> = port
        .descendants_with_tokens()
        .filter_map(|el| match el {
            SyntaxElement::Token(tok) if !tok.kind().is_trivia() => Some(tok),
            _ => None,
        })
        .collect();
    if sig.len() >= 4
        && matches!(sig[0].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
        && sig[1].kind() == SyntaxKind::DOT
        && matches!(sig[2].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
    {
        return Some(format!("{}.{}", sig[0].text().trim(), sig[2].text().trim()));
    }
    if sig.len() >= 2
        && matches!(sig[0].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
        && matches!(sig[1].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
    {
        return Some(sig[0].text().trim().to_owned());
    }
    None
}

fn collect_port_decl(node: &SyntaxNode, locals: &mut Vec<LocalEntry>) {
    let type_name = node
        .children()
        .find(|n| n.kind() == SyntaxKind::TYPE_REF)
        .and_then(|tr| extract_named_type(&tr));
    let inline_fields = node
        .descendants()
        .find(|n| matches!(n.kind(), SyntaxKind::STRUCT_TYPE | SyntaxKind::UNION_TYPE))
        .map(|st| extract_struct_fields(&st))
        .unwrap_or_default();
    let base_dims = count_aggregate_type_dims(node);
    let detail = compact_type_prefix(node);
    for decl in node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
    {
        if let Some(name) = first_ident(&decl) {
            locals.push(LocalEntry {
                name,
                kind: SvCompletionKind::Port,
                detail: Some(detail.clone()),
                type_name: type_name.clone(),
                inline_fields: inline_fields.clone(),
                array_dims: base_dims + count_direct_dims(&decl),
            });
        }
    }
}

pub(super) fn collect_var_decl(node: &SyntaxNode, locals: &mut Vec<LocalEntry>) {
    let type_name = node
        .children()
        .find(|n| n.kind() == SyntaxKind::TYPE_REF)
        .and_then(|tr| extract_named_type(&tr));
    let inline_fields = node
        .descendants()
        .find(|n| matches!(n.kind(), SyntaxKind::STRUCT_TYPE | SyntaxKind::UNION_TYPE))
        .map(|st| extract_struct_fields(&st))
        .unwrap_or_default();
    let base_dims = count_aggregate_type_dims(node);
    if let Some(en) = node
        .descendants()
        .find(|n| n.kind() == SyntaxKind::ENUM_TYPE)
    {
        for variant in en
            .children()
            .filter(|n| n.kind() == SyntaxKind::ENUM_VARIANT)
        {
            if let Some(vname) = first_ident(&variant) {
                locals.push(LocalEntry {
                    name: vname,
                    kind: SvCompletionKind::EnumMember,
                    detail: Some("Enum variant".to_owned()),
                    type_name: None,
                    inline_fields: Vec::new(),
                    array_dims: 0,
                });
            }
        }
    }
    let detail = compact_type_prefix(node);
    for decl in node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
    {
        if let Some(name) = first_ident(&decl) {
            locals.push(LocalEntry {
                name,
                kind: SvCompletionKind::Signal,
                detail: (!detail.is_empty()).then_some(detail.clone()),
                type_name: type_name.clone(),
                inline_fields: inline_fields.clone(),
                array_dims: base_dims + count_direct_dims(&decl),
            });
        }
    }
}

fn collect_instantiation(node: &SyntaxNode, locals: &mut Vec<LocalEntry>) {
    let Some(target) = node
        .children()
        .find(|n| n.kind() == SyntaxKind::TYPE_REF)
        .and_then(|tr| first_ident_descendant(&tr))
        .or_else(|| first_ident(node))
    else {
        return;
    };
    for inst in node.children().filter(|n| n.kind() == SyntaxKind::INSTANCE) {
        if let Some(name) = first_ident(&inst) {
            locals.push(LocalEntry {
                name,
                kind: SvCompletionKind::Instance,
                detail: Some(format!("instance of {target}")),
                type_name: Some(target.clone()),
                inline_fields: Vec::new(),
                array_dims: count_direct_dims(&inst),
            });
        }
    }
}

fn extract_named_type(type_ref: &SyntaxNode) -> Option<String> {
    let sig: Vec<_> = type_ref
        .descendants_with_tokens()
        .filter_map(|el| match el {
            SyntaxElement::Token(tok) if !tok.kind().is_trivia() => Some(tok),
            _ => None,
        })
        .collect();
    // Look for `pkg::type_name` or `iface.modport` or bare `type_name` before any `[`.
    if sig.len() >= 3
        && matches!(sig[0].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
        && sig[1].kind() == SyntaxKind::COLON_COLON
        && matches!(sig[2].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
    {
        return Some(format!(
            "{}::{}",
            sig[0].text().trim(),
            sig[2].text().trim()
        ));
    }
    if sig.len() >= 3
        && matches!(sig[0].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
        && sig[1].kind() == SyntaxKind::DOT
        && matches!(sig[2].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
    {
        return Some(format!("{}.{}", sig[0].text().trim(), sig[2].text().trim()));
    }
    if let Some(first) = sig.first()
        && matches!(first.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
    {
        return Some(first.text().trim().to_owned());
    }
    None
}

fn compact_type_prefix(node: &SyntaxNode) -> String {
    let mut parts = Vec::new();
    for el in node.children_with_tokens() {
        match el {
            SyntaxElement::Node(child) if child.kind() == SyntaxKind::DECLARATOR => break,
            SyntaxElement::Node(child) => {
                let s: String = child
                    .descendants_with_tokens()
                    .filter_map(|inner| match inner {
                        SyntaxElement::Token(tok) if !tok.kind().is_trivia() => {
                            Some(tok.text().trim().to_owned())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                if !s.is_empty() {
                    parts.push(s);
                }
            }
            SyntaxElement::Token(tok) if !tok.kind().is_trivia() => {
                parts.push(tok.text().trim().to_owned());
            }
            _ => {}
        }
    }
    parts.join(" ")
}

pub(super) fn unit_name(node: &SyntaxNode) -> Option<String> {
    let mut saw_kw = false;
    for el in node.children_with_tokens() {
        let SyntaxElement::Token(tok) = el else {
            continue;
        };
        if tok.kind().is_trivia() {
            continue;
        }
        if !saw_kw {
            if matches!(
                tok.kind(),
                SyntaxKind::MODULE_KW
                    | SyntaxKind::MACROMODULE_KW
                    | SyntaxKind::INTERFACE_KW
                    | SyntaxKind::PACKAGE_KW
                    | SyntaxKind::CLASS_KW
                    | SyntaxKind::PROGRAM_KW
            ) {
                saw_kw = true;
            }
            continue;
        }
        if matches!(tok.kind(), SyntaxKind::AUTOMATIC_KW | SyntaxKind::STATIC_KW) {
            continue;
        }
        if matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            return Some(tok.text().trim().to_owned());
        }
    }
    None
}

pub(super) fn subroutine_name(node: &SyntaxNode) -> Option<String> {
    // Find the last IDENT before `(` or `;` in the function/task header.
    let mut last_ident = None;
    for el in node.children_with_tokens() {
        let SyntaxElement::Token(tok) = el else {
            continue;
        };
        match tok.kind() {
            SyntaxKind::L_PAREN | SyntaxKind::SEMICOLON => break,
            SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT => {
                last_ident = Some(tok.text().trim().to_owned());
            }
            _ => {}
        }
    }
    last_ident
}
