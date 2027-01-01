use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
};

use alchitry_diagnostics::FileId;
use astli::{
    parse::SyntaxTree,
    syntax::{SyntaxElement, SyntaxKind, SyntaxNode, tokenize},
};
use text_size::{TextRange, TextSize};

use crate::{
    SvBits, SvDirection, SvElaborationSession, SvLocalKind, SvModule, SvPort, SvSignalKind,
    SvSource, SvSymbolKey, SvType,
};

/// Formatted declaration and optional resolved/elaborated detail for SV hover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvHoverDeclaration {
    pub line: String,
    pub detail: Option<String>,
}

/// Formats an AST- and elaboration-backed hover declaration for a SystemVerilog symbol,
/// reusing an existing [`SvElaborationSession`] instead of rebuilding one per hover request.
pub fn format_sv_declaration_hover_with_session(
    decl_path: &Path,
    decl_text: &str,
    decl_range: TextRange,
    key: &SvSymbolKey,
    modules: &[SvModule],
    session: Option<&SvElaborationSession>,
) -> Option<SvHoverDeclaration> {
    let tree = SyntaxTree::parse(decl_path.to_owned(), decl_text.to_owned());
    let root = tree.root();
    let offset = TextSize::from(u32::from(decl_range.start()));
    let token = root.token_at_offset(offset).max_by_key(|candidate| {
        (
            candidate.text_range().start() == offset,
            !candidate.kind().is_trivia(),
        )
    });

    match key {
        SvSymbolKey::Module(module_name) => {
            let line = token
                .as_ref()
                .and_then(|tok| find_ancestor(tok, SyntaxKind::MODULE_DECL))
                .and_then(|node| format_module_header(&node))
                .or_else(|| {
                    modules
                        .iter()
                        .find(|m| m.name == *module_name)
                        .map(format_sv_module_signature)
                })?;
            let detail = modules.iter().find(|m| m.name == *module_name).map(|m| {
                let overridable = m.params.iter().filter(|p| !p.local).count();
                let total_ports = m.ports.len() + m.interface_ports.len();
                format!(
                    "{overridable} parameter{}, {total_ports} port{}",
                    if overridable == 1 { "" } else { "s" },
                    if total_ports == 1 { "" } else { "s" }
                )
            });
            Some(SvHoverDeclaration { line, detail })
        }
        SvSymbolKey::Interface(iface_name) => {
            let iface_node = token
                .as_ref()
                .and_then(|tok| find_ancestor(tok, SyntaxKind::INTERFACE_DECL));
            let line = iface_node
                .as_ref()
                .and_then(format_interface_header)
                .unwrap_or_else(|| format!("interface {iface_name}"));
            let detail = iface_node.as_ref().and_then(summarize_interface_body);
            Some(SvHoverDeclaration { line, detail })
        }
        SvSymbolKey::Package(pkg_name) => {
            let pkg_node = token
                .as_ref()
                .and_then(|tok| find_ancestor(tok, SyntaxKind::PACKAGE_DECL));
            let line = format!("package {pkg_name}");
            let detail = pkg_node.as_ref().and_then(summarize_package_body);
            Some(SvHoverDeclaration { line, detail })
        }
        SvSymbolKey::Port(module_name, port_name) => {
            let module = modules.iter().find(|m| m.name == *module_name);
            let sv_port = module.and_then(|m| m.ports.iter().find(|p| p.name == *port_name));
            let sv_iface_port =
                module.and_then(|m| m.interface_ports.iter().find(|p| p.name == *port_name));

            let cst_line = token
                .as_ref()
                .and_then(|tok| format_port_from_cst(tok, port_name));

            let line = match cst_line {
                Some(line) if has_direction_prefix(&line) || sv_iface_port.is_some() => line,
                _ => {
                    if let Some(iface) = sv_iface_port {
                        match &iface.modport {
                            Some(mp) => format!("{}.{} {}", iface.interface_name, mp, iface.name),
                            None => format!("{} {}", iface.interface_name, iface.name),
                        }
                    } else if let Some(port) = sv_port {
                        format_sv_port(port)
                    } else {
                        cst_line?
                    }
                }
            };

            let detail = if let Some(iface) = sv_iface_port {
                Some(match &iface.modport {
                    Some(mp) => format!("Interface port `{}.{mp}`", iface.interface_name),
                    None => format!("Interface port `{}`", iface.interface_name),
                })
            } else {
                sv_port.and_then(describe_sv_port_type)
            };

            Some(SvHoverDeclaration { line, detail })
        }
        SvSymbolKey::Param(module_name, param_name) => {
            let line = token
                .as_ref()
                .and_then(|tok| format_param_from_cst(tok, param_name))
                .or_else(|| {
                    modules
                        .iter()
                        .find(|m| m.name == *module_name)
                        .and_then(|m| m.params.iter().find(|p| p.name == *param_name))
                        .map(|p| {
                            let kw = if p.local { "localparam" } else { "parameter" };
                            match &p.default {
                                Some(bits) => format!("{kw} {} = {}", p.name, format_sv_bits(bits)),
                                None => format!("{kw} {}", p.name),
                            }
                        })
                })?;
            let detail = modules
                .iter()
                .find(|m| m.name == *module_name)
                .and_then(|m| m.params.iter().find(|p| p.name == *param_name))
                .and_then(|p| {
                    if p.is_type {
                        Some("Type parameter".to_owned())
                    } else {
                        p.default
                            .as_ref()
                            .map(|bits| format!("Evaluated value: {}", format_sv_bits_detail(bits)))
                    }
                });
            Some(SvHoverDeclaration { line, detail })
        }
        SvSymbolKey::Field(_, _) => {
            let tok = token.as_ref()?;
            let member_node = find_ancestor(tok, SyntaxKind::STRUCT_MEMBER)?;
            let name = decl_text
                .get(usize::from(decl_range.start())..usize::from(decl_range.end()))
                .unwrap_or_default();
            let line = format_member_declarator(&member_node, name)
                .unwrap_or_else(|| clean_sv_node(&member_node));
            let enclosing = find_enclosing_typedef_name(tok);
            let detail = enclosing.map(|parent| format!("Field of `{parent}`"));
            Some(SvHoverDeclaration { line, detail })
        }
        SvSymbolKey::Macro(_, _) => {
            let line = token
                .as_ref()
                .and_then(|tok| find_ancestor(tok, SyntaxKind::DIRECTIVE))
                .map(|node| clean_sv_directive(&node))
                .or_else(|| extract_macro_line(decl_text, usize::from(decl_range.start())))?;
            Some(SvHoverDeclaration { line, detail: None })
        }
        SvSymbolKey::Class(_, _) => {
            let tok = token.as_ref()?;
            let class_node = find_ancestor(tok, SyntaxKind::CLASS_DECL)?;
            let line = format_class_header(&class_node)?;
            Some(SvHoverDeclaration { line, detail: None })
        }
        SvSymbolKey::Local(decl_file, _, local_kind) => {
            let tok = token.as_ref()?;
            let name = decl_text
                .get(usize::from(decl_range.start())..usize::from(decl_range.end()))
                .unwrap_or_default();
            format_local_hover(tok, name, *decl_file, *local_kind, modules, session)
        }
        SvSymbolKey::Include(_) => None,
    }
}

/// Formats an AST- and elaboration-backed hover declaration for a SystemVerilog symbol.
///
/// Prefer [`format_sv_declaration_hover_with_session`] on interactive hover paths so a
/// revision-cached [`SvElaborationSession`] is reused instead of rebuilt per request.
#[allow(clippy::too_many_arguments)]
pub fn format_sv_declaration_hover(
    decl_path: &Path,
    decl_text: &str,
    decl_range: TextRange,
    key: &SvSymbolKey,
    modules: &[SvModule],
    sources: &[SvSource],
    headers: &[SvSource],
    defines: &[(String, String)],
    include_dirs: &[PathBuf],
) -> Option<SvHoverDeclaration> {
    let needs_elab = matches!(
        key,
        SvSymbolKey::Local(_, _, SvLocalKind::Net | SvLocalKind::Variable)
    ) && (!sources.is_empty() || !headers.is_empty());
    let session = needs_elab
        .then(|| {
            SvElaborationSession::new_with_config(sources, headers, &[], defines, include_dirs, &[])
        })
        .flatten();
    format_sv_declaration_hover_with_session(
        decl_path,
        decl_text,
        decl_range,
        key,
        modules,
        session.as_ref(),
    )
}

/// Returns `(attribute_name, name_range)` if `offset` lies on a SystemVerilog
/// attribute specification inside `(* ... *)`, ignoring `always @(*)` and comments/strings.
pub fn sv_attribute_at_offset(text: &str, offset: usize) -> Option<(String, TextRange)> {
    let cursor = offset.min(text.len());
    let raw = tokenize(text);
    let mut prev_sig: Option<SyntaxKind> = None;
    let mut i = 0usize;

    while i < raw.len() {
        let tok = raw[i];
        if tok.kind == SyntaxKind::L_PAREN
            && prev_sig != Some(SyntaxKind::AT)
            && i + 1 < raw.len()
            && raw[i + 1].kind == SyntaxKind::STAR
            && tok.end == raw[i + 1].start
        {
            // Find matching closing `*)`, bounded to the current statement/unit.
            let mut close = None;
            let mut j = i + 2;
            while j + 1 < raw.len() {
                if matches!(
                    raw[j].kind,
                    SyntaxKind::SEMICOLON
                        | SyntaxKind::ENDMODULE_KW
                        | SyntaxKind::ENDINTERFACE_KW
                        | SyntaxKind::ENDPACKAGE_KW
                        | SyntaxKind::ENDCLASS_KW
                ) {
                    break;
                }
                if raw[j].kind == SyntaxKind::STAR
                    && raw[j + 1].kind == SyntaxKind::R_PAREN
                    && raw[j].end == raw[j + 1].start
                {
                    close = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(close_idx) = close {
                let block_start = tok.start as usize;
                let block_end = raw[close_idx + 1].end as usize;
                if (block_start..=block_end).contains(&cursor) {
                    let mut paren_depth = 0usize;
                    let mut bracket_depth = 0usize;
                    let mut brace_depth = 0usize;
                    let mut current_name: Option<(String, TextRange)> = None;
                    let mut saw_eq = false;

                    for inner in &raw[(i + 2)..close_idx] {
                        if inner.kind.is_trivia() || inner.start >= inner.end {
                            continue;
                        }
                        match inner.kind {
                            SyntaxKind::L_PAREN => paren_depth += 1,
                            SyntaxKind::R_PAREN => paren_depth = paren_depth.saturating_sub(1),
                            SyntaxKind::L_BRACK => bracket_depth += 1,
                            SyntaxKind::R_BRACK => {
                                bracket_depth = bracket_depth.saturating_sub(1);
                            }
                            SyntaxKind::L_BRACE => brace_depth += 1,
                            SyntaxKind::R_BRACE => brace_depth = brace_depth.saturating_sub(1),
                            SyntaxKind::COMMA
                                if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 =>
                            {
                                current_name = None;
                                saw_eq = false;
                                continue;
                            }
                            SyntaxKind::EQ
                                if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 =>
                            {
                                saw_eq = true;
                            }
                            _ => {}
                        }

                        if current_name.is_none()
                            && matches!(inner.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
                        {
                            let s = inner.start as usize;
                            let e = inner.end as usize;
                            if let Some(name_str) = text.get(s..e) {
                                let trimmed = name_str.trim();
                                let range = TextRange::new(
                                    TextSize::from(inner.start),
                                    TextSize::from(inner.end),
                                );
                                current_name = Some((trimmed.to_owned(), range));
                            }
                        }

                        let s = inner.start as usize;
                        let e = inner.end as usize;
                        if (s..=e).contains(&cursor)
                            && let Some((ref name, range)) = current_name
                        {
                            // If hovering an identifier inside an expression value (e.g. a localparam),
                            // let normal symbol hover handle it instead of the attribute hover.
                            if saw_eq
                                && matches!(
                                    inner.kind,
                                    SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT
                                )
                            {
                                return None;
                            }
                            return Some((name.clone(), range));
                        }
                    }
                    return None;
                }
                prev_sig = Some(SyntaxKind::R_PAREN);
                i = close_idx + 2;
                continue;
            }
        }
        if !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF {
            prev_sig = Some(tok.kind);
        }
        i += 1;
    }

    None
}

fn format_local_hover(
    tok: &astli::syntax::SyntaxToken,
    name: &str,
    _decl_file: FileId,
    local_kind: SvLocalKind,
    modules: &[SvModule],
    session: Option<&SvElaborationSession>,
) -> Option<SvHoverDeclaration> {
    match local_kind {
        SvLocalKind::Typedef | SvLocalKind::Struct | SvLocalKind::Enum => {
            if let Some(typedef_node) = find_ancestor(tok, SyntaxKind::TYPEDEF) {
                let line = format_typedef_decl(&typedef_node);
                let detail = describe_typedef_node(&typedef_node);
                return Some(SvHoverDeclaration { line, detail });
            }
            if let Some(var_node) = find_ancestor(tok, SyntaxKind::VAR_DECL) {
                return Some(SvHoverDeclaration {
                    line: format_var_declarator(&var_node, name)
                        .unwrap_or_else(|| clean_sv_node(&var_node)),
                    detail: None,
                });
            }
            None
        }
        SvLocalKind::EnumVariant => {
            let variant = find_ancestor(tok, SyntaxKind::ENUM_VARIANT)?;
            let line = clean_sv_node(&variant);
            let detail = find_enclosing_typedef_name(tok)
                .map(|enclosing| format!("Variant of enum `{enclosing}`"));
            Some(SvHoverDeclaration { line, detail })
        }
        SvLocalKind::Parameter => {
            let line = format_param_from_cst(tok, name)?;
            let detail = find_ancestor(tok, SyntaxKind::MODULE_DECL)
                .and_then(|m| design_unit_name(&m))
                .and_then(|mod_name| {
                    modules
                        .iter()
                        .find(|m| m.name == mod_name)
                        .and_then(|m| m.params.iter().find(|p| p.name == name))
                        .and_then(|p| {
                            p.default.as_ref().map(|bits| {
                                format!("Evaluated value: {}", format_sv_bits_detail(bits))
                            })
                        })
                });
            Some(SvHoverDeclaration { line, detail })
        }
        SvLocalKind::Function => {
            let node = find_ancestor(tok, SyntaxKind::FUNCTION_DECL)?;
            let line = format_subroutine_header(&node, SyntaxKind::FUNCTION_KW)?;
            Some(SvHoverDeclaration { line, detail: None })
        }
        SvLocalKind::Task => {
            let node = find_ancestor(tok, SyntaxKind::TASK_DECL)?;
            let line = format_subroutine_header(&node, SyntaxKind::TASK_KW)?;
            Some(SvHoverDeclaration { line, detail: None })
        }
        SvLocalKind::Instance => {
            let inst_stmt = find_ancestor(tok, SyntaxKind::INSTANTIATION)?;
            let line = format_instantiation_header(&inst_stmt, name)?;
            Some(SvHoverDeclaration { line, detail: None })
        }
        SvLocalKind::Modport => {
            let modport = find_ancestor(tok, SyntaxKind::MODPORT)
                .or_else(|| find_ancestor(tok, SyntaxKind::MODPORT_DECL))?;
            let line = format!(
                "modport {}",
                clean_sv_node(&modport).trim_start_matches("modport").trim()
            );
            let detail = find_ancestor(tok, SyntaxKind::INTERFACE_DECL)
                .and_then(|i| design_unit_name(&i))
                .map(|iface| format!("Modport of interface `{iface}`"));
            Some(SvHoverDeclaration { line, detail })
        }
        SvLocalKind::Net | SvLocalKind::Variable | SvLocalKind::Genvar | SvLocalKind::Other => {
            let line = if let Some(var_node) = find_ancestor(tok, SyntaxKind::VAR_DECL) {
                format_var_declarator(&var_node, name).unwrap_or_else(|| clean_sv_node(&var_node))
            } else if let Some(port_node) = find_ancestor(tok, SyntaxKind::PORT_DECL)
                .or_else(|| find_ancestor(tok, SyntaxKind::PORT))
            {
                clean_sv_node(&port_node)
            } else {
                let param_node = find_ancestor(tok, SyntaxKind::PARAM_DECL)?;
                format_param_from_node(&param_node, name)
                    .unwrap_or_else(|| clean_sv_node(&param_node))
            };

            // Attach elaborated bit width & signedness for module-scope nets/variables.
            let detail = if matches!(local_kind, SvLocalKind::Net | SvLocalKind::Variable)
                && let Some(session) = session
                && let Some(mod_node) = find_ancestor(tok, SyntaxKind::MODULE_DECL)
                && let Some(mod_name) = design_unit_name(&mod_node)
            {
                elaborated_signal_detail(&mod_name, name, session)
            } else {
                None
            };
            Some(SvHoverDeclaration { line, detail })
        }
        SvLocalKind::Block => Some(SvHoverDeclaration {
            line: format!("begin : {name}"),
            detail: Some("Named block".to_owned()),
        }),
    }
}

fn elaborated_signal_detail(
    module_name: &str,
    signal_name: &str,
    session: &SvElaborationSession,
) -> Option<String> {
    let elaborated = session.elaborate_module_cached(module_name)?;
    let sig = elaborated.signals.iter().find(|s| s.name == signal_name)?;
    let sign = if sig.signed { "signed" } else { "unsigned" };
    let kind_label = signal_kind_label(sig.kind);
    match sig.width_bits {
        Some(1) => Some(format!("1-bit {sign} ({kind_label})")),
        Some(bits) => Some(format!("{bits}-bit {sign} ({kind_label})")),
        None => sig
            .width_label
            .as_ref()
            .map(|lbl| format!("{lbl} {sign} ({kind_label})")),
    }
}

fn signal_kind_label(kind: SvSignalKind) -> &'static str {
    match kind {
        SvSignalKind::Input => "input port",
        SvSignalKind::Output => "output port",
        SvSignalKind::InOut => "inout port",
        SvSignalKind::Wire => "net",
        SvSignalKind::Reg => "reg",
        SvSignalKind::Logic => "logic",
    }
}

fn find_ancestor(tok: &astli::syntax::SyntaxToken, kind: SyntaxKind) -> Option<SyntaxNode> {
    tok.parent_ancestors().find(|node| node.kind() == kind)
}

fn design_unit_name(node: &SyntaxNode) -> Option<String> {
    let mut saw_kw = false;
    for child in node.children_with_tokens() {
        let SyntaxElement::Token(tok) = child else {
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
        // Skip optional lifetime keyword (`automatic` / `static`) or `virtual`.
        if matches!(tok.kind(), SyntaxKind::AUTOMATIC_KW | SyntaxKind::STATIC_KW) {
            continue;
        }
        if matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            return Some(tok.text().trim().to_owned());
        }
    }
    None
}

fn format_module_header(module_node: &SyntaxNode) -> Option<String> {
    let name = design_unit_name(module_node)?;
    let param_items = module_node
        .children()
        .find(|n| n.kind() == SyntaxKind::PARAM_PORT_LIST)
        .map(|list| {
            list.children()
                .filter(|n| n.kind() == SyntaxKind::PARAM_DECL)
                .map(|p| clean_sv_node(&p))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    // Collect non-ANSI body `PORT_DECL`s keyed by port identifier so we can display full
    // typed declarations even for Verilog-1995/2001 non-ANSI module headers.
    let mut non_ansi_decls: Vec<(String, String)> = Vec::new();
    for port_decl in module_node
        .children()
        .filter(|n| n.kind() == SyntaxKind::PORT_DECL)
    {
        let full = clean_sv_node(&port_decl);
        for decl in port_decl
            .children()
            .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
        {
            if let Some(id) = first_ident_text(&decl) {
                let single =
                    format_port_decl_single(&port_decl, &id).unwrap_or_else(|| full.clone());
                non_ansi_decls.push((id, single));
            }
        }
    }

    let port_items = module_node
        .children()
        .find(|n| n.kind() == SyntaxKind::PORT_LIST)
        .map(|list| {
            list.children()
                .filter(|n| n.kind() == SyntaxKind::PORT)
                .map(|p| {
                    let cleaned = clean_sv_node(&p);
                    if !has_direction_prefix(&cleaned)
                        && let Some((_, resolved)) =
                            non_ansi_decls.iter().find(|(id, _)| id == cleaned.trim())
                    {
                        return resolved.clone();
                    }
                    cleaned
                })
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    Some(format_header_block(
        "module",
        &name,
        &param_items,
        &port_items,
    ))
}

fn format_interface_header(iface_node: &SyntaxNode) -> Option<String> {
    let name = design_unit_name(iface_node)?;
    let param_items = iface_node
        .children()
        .find(|n| n.kind() == SyntaxKind::PARAM_PORT_LIST)
        .map(|list| {
            list.children()
                .filter(|n| n.kind() == SyntaxKind::PARAM_DECL)
                .map(|p| clean_sv_node(&p))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let port_items = iface_node
        .children()
        .find(|n| n.kind() == SyntaxKind::PORT_LIST)
        .map(|list| {
            list.children()
                .filter(|n| n.kind() == SyntaxKind::PORT)
                .map(|p| clean_sv_node(&p))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(format_header_block(
        "interface",
        &name,
        &param_items,
        &port_items,
    ))
}

fn format_header_block(keyword: &str, name: &str, params: &[String], ports: &[String]) -> String {
    let mut out = format!("{keyword} {name}");
    if !params.is_empty() {
        if params.len() <= 2 && params.iter().map(String::len).sum::<usize>() < 60 {
            let _ = write!(out, " #({})", params.join(", "));
        } else {
            out.push_str(" #(\n");
            for (idx, param) in params.iter().enumerate() {
                let comma = if idx + 1 < params.len() { "," } else { "" };
                let _ = writeln!(out, "    {param}{comma}");
            }
            out.push(')');
        }
    }
    if !ports.is_empty() {
        if ports.len() <= 2 && ports.iter().map(String::len).sum::<usize>() < 60 {
            let _ = write!(out, " ({})", ports.join(", "));
        } else {
            out.push_str(" (\n");
            for (idx, port) in ports.iter().enumerate() {
                let comma = if idx + 1 < ports.len() { "," } else { "" };
                let _ = writeln!(out, "    {port}{comma}");
            }
            out.push(')');
        }
    }
    out
}

fn format_sv_module_signature(module: &SvModule) -> String {
    let params: Vec<String> = module
        .params
        .iter()
        .filter(|p| !p.local)
        .map(|p| match &p.default {
            Some(bits) => format!("parameter {} = {}", p.name, format_sv_bits(bits)),
            None if p.is_type => format!("parameter type {}", p.name),
            None => format!("parameter {}", p.name),
        })
        .collect();
    let mut ports: Vec<String> = module.ports.iter().map(format_sv_port).collect();
    for iface in &module.interface_ports {
        ports.push(match &iface.modport {
            Some(mp) => format!("{}.{} {}", iface.interface_name, mp, iface.name),
            None => format!("{} {}", iface.interface_name, iface.name),
        });
    }
    format_header_block("module", &module.name, &params, &ports)
}

fn format_sv_port(port: &SvPort) -> String {
    let dir = match port.direction {
        SvDirection::Input => "input ",
        SvDirection::Output => "output ",
        SvDirection::InOut => "inout ",
        SvDirection::Ref => "ref ",
        SvDirection::Unspecified => "",
    };
    let sign = if port.signed { " signed" } else { "" };
    let packed = if port.packed_ranges.is_empty() {
        String::new()
    } else {
        format!(" {}", port.packed_ranges.join(""))
    };
    let unpacked = if port.unpacked_ranges.is_empty() {
        String::new()
    } else {
        format!(" {}", port.unpacked_ranges.join(""))
    };
    format!("{dir}logic{sign}{packed} {}{unpacked}", port.name)
}

fn describe_sv_port_type(port: &SvPort) -> Option<String> {
    let sign = if port.signed { "signed" } else { "unsigned" };
    match &port.ty {
        SvType::Bits { width, range } => {
            let range_str = range
                .map(|r| format!(" [{}:{}]", r.left, r.right))
                .unwrap_or_default();
            Some(format!("{width}-bit {sign}{range_str}"))
        }
        SvType::Struct {
            name,
            width,
            members,
        } => {
            let label = name
                .as_deref()
                .map(|n| format!("packed struct `{n}`"))
                .unwrap_or_else(|| "packed struct".to_owned());
            let fields: Vec<String> = members
                .iter()
                .take(8)
                .map(|(fname, fty)| match fty.bit_count() {
                    Some(bits) => format!("{fname}: {bits}b"),
                    None => fname.clone(),
                })
                .collect();
            let ellipsis = if members.len() > 8 { ", ..." } else { "" };
            Some(format!(
                "{label} ({width} bits): {{ {}{ellipsis} }}",
                fields.join(", ")
            ))
        }
        SvType::Array { .. } => {
            let total = port.ty.bit_count();
            let mut dims = Vec::new();
            let mut cur = &port.ty;
            while let SvType::Array {
                range,
                packed,
                element,
                ..
            } = cur
            {
                let kind = if *packed { "packed" } else { "unpacked" };
                dims.push(format!("{kind} [{}:{}]", range.left, range.right));
                cur = element;
            }
            let elem_desc = match cur {
                SvType::Bits { width, .. } => format!("{width}-bit {sign}"),
                SvType::Struct { name, width, .. } => {
                    let sname = name.as_deref().unwrap_or("struct");
                    format!("`{sname}` ({width} bits)")
                }
                _ => sign.to_owned(),
            };
            match total {
                Some(bits) => Some(format!(
                    "{} of {elem_desc} ({bits} bits total)",
                    dims.join(" ")
                )),
                None => Some(format!("{} of {elem_desc}", dims.join(" "))),
            }
        }
        SvType::Unknown => None,
    }
}

fn format_port_from_cst(tok: &astli::syntax::SyntaxToken, port_name: &str) -> Option<String> {
    if let Some(port_decl) = find_ancestor(tok, SyntaxKind::PORT_DECL) {
        return format_port_decl_single(&port_decl, port_name)
            .or_else(|| Some(clean_sv_node(&port_decl)));
    }
    if let Some(port_node) = find_ancestor(tok, SyntaxKind::PORT) {
        let cleaned = clean_sv_node(&port_node);
        if has_direction_prefix(&cleaned) {
            return Some(cleaned);
        }
        // Non-ANSI port name inside `module m (a, b);`: search body `PORT_DECL`s.
        if let Some(module_node) = find_ancestor(tok, SyntaxKind::MODULE_DECL) {
            for port_decl in module_node
                .children()
                .filter(|n| n.kind() == SyntaxKind::PORT_DECL)
            {
                if let Some(single) = format_port_decl_single(&port_decl, port_name) {
                    return Some(single);
                }
            }
        }
        return Some(cleaned);
    }
    None
}

fn format_port_decl_single(port_decl: &SyntaxNode, target_name: &str) -> Option<String> {
    let declarators: Vec<SyntaxNode> = port_decl
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
        .collect();
    if declarators.is_empty() {
        return None;
    }
    let matching = declarators
        .iter()
        .find(|d| first_ident_text(d).as_deref() == Some(target_name))?;
    if declarators.len() == 1 {
        return Some(clean_sv_node(port_decl));
    }
    let prefix = clean_prefix_before_first_declarator(port_decl);
    let decl_text = clean_sv_node(matching);
    Some(if prefix.is_empty() {
        decl_text
    } else {
        format!("{prefix} {decl_text}")
    })
}

fn format_param_from_cst(tok: &astli::syntax::SyntaxToken, target_name: &str) -> Option<String> {
    let param_decl = find_ancestor(tok, SyntaxKind::PARAM_DECL)?;
    format_param_from_node(&param_decl, target_name)
}

fn format_param_from_node(param_decl: &SyntaxNode, target_name: &str) -> Option<String> {
    let declarators: Vec<SyntaxNode> = param_decl
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
        .collect();
    if declarators.len() <= 1 {
        return Some(clean_sv_node(param_decl));
    }
    let matching = declarators
        .iter()
        .find(|d| first_ident_text(d).as_deref() == Some(target_name))?;
    let prefix = clean_prefix_before_first_declarator(param_decl);
    let decl_text = clean_sv_node(matching);
    Some(if prefix.is_empty() {
        decl_text
    } else {
        format!("{prefix} {decl_text}")
    })
}

fn format_var_declarator(var_decl: &SyntaxNode, target_name: &str) -> Option<String> {
    let declarators: Vec<SyntaxNode> = var_decl
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
        .collect();
    if declarators.len() <= 1 {
        return Some(clean_sv_node(var_decl));
    }
    let matching = declarators
        .iter()
        .find(|d| first_ident_text(d).as_deref() == Some(target_name))?;
    let prefix = clean_prefix_before_first_declarator(var_decl);
    let decl_text = clean_sv_node(matching);
    Some(if prefix.is_empty() {
        decl_text
    } else {
        format!("{prefix} {decl_text}")
    })
}

fn format_member_declarator(member_node: &SyntaxNode, target_name: &str) -> Option<String> {
    let declarators: Vec<SyntaxNode> = member_node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
        .collect();
    if declarators.len() <= 1 {
        return Some(clean_sv_node(member_node));
    }
    let matching = declarators
        .iter()
        .find(|d| first_ident_text(d).as_deref() == Some(target_name))?;
    let prefix = clean_prefix_before_first_declarator(member_node);
    let decl_text = clean_sv_node(matching);
    Some(if prefix.is_empty() {
        decl_text
    } else {
        format!("{prefix} {decl_text}")
    })
}

fn format_typedef_decl(typedef_node: &SyntaxNode) -> String {
    // Format multi-field structs / enums cleanly across lines; keep simple typedefs one-line.
    let has_aggregate = typedef_node.descendants().any(|n| {
        matches!(
            n.kind(),
            SyntaxKind::STRUCT_TYPE | SyntaxKind::UNION_TYPE | SyntaxKind::ENUM_TYPE
        )
    });
    if !has_aggregate {
        return clean_sv_node(typedef_node);
    }
    let raw = clean_sv_node(typedef_node);
    if raw.len() <= 80 {
        return raw;
    }
    // Pretty-print struct/union/enum members across indented lines without splitting inside
    // nested `{ ... }` (nested structs/unions, concatenations like `{a, b}`) or `(...)`/`[...]`.
    if let Some(open) = raw.find('{')
        && let Some(close) = raw.rfind('}')
        && open < close
    {
        let head = raw[..=open].trim_end();
        let body = raw[open + 1..close].trim();
        let tail = raw[close..].trim();
        let semi_items = split_top_level(body, ';');
        let has_top_semi = has_top_level_char(body, ';');
        let (items, sep) = if has_top_semi {
            (semi_items, ";")
        } else {
            (split_top_level(body, ','), ",")
        };
        let mut out = String::new();
        let _ = writeln!(out, "{head}");
        for (idx, item) in items.iter().take(16).enumerate() {
            let suffix = if sep == ";" || idx + 1 < items.len() {
                sep
            } else {
                ""
            };
            let _ = writeln!(out, "    {item}{suffix}");
        }
        if items.len() > 16 {
            let _ = writeln!(out, "    // ... ({} more)", items.len() - 16);
        }
        out.push_str(tail);
        return out;
    }
    raw
}

fn has_top_level_char(text: &str, needle: char) -> bool {
    let mut brace = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for ch in text.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => brace += 1,
            '}' => brace = brace.saturating_sub(1),
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            c if c == needle && brace == 0 && paren == 0 && bracket == 0 => return true,
            _ => {}
        }
    }
    false
}

fn split_top_level(text: &str, delim: char) -> Vec<&str> {
    let mut items = Vec::new();
    let mut brace = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => brace += 1,
            '}' => brace = brace.saturating_sub(1),
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            c if c == delim && brace == 0 && paren == 0 && bracket == 0 => {
                let piece = text[start..idx].trim();
                if !piece.is_empty() {
                    items.push(piece);
                }
                start = idx + ch.len_utf8();
            }
            _ => {}
        }
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        items.push(tail);
    }
    items
}

fn describe_typedef_node(typedef_node: &SyntaxNode) -> Option<String> {
    if let Some(st) = typedef_node
        .descendants()
        .find(|n| n.kind() == SyntaxKind::STRUCT_TYPE)
    {
        let field_count = st
            .children()
            .filter(|n| n.kind() == SyntaxKind::STRUCT_MEMBER)
            .count();
        let packed = st
            .children_with_tokens()
            .any(|el| el.kind() == SyntaxKind::PACKED_KW);
        let qualifier = if packed { "Packed struct" } else { "Struct" };
        return Some(format!(
            "{qualifier} with {field_count} field{}",
            if field_count == 1 { "" } else { "s" }
        ));
    }
    if let Some(un) = typedef_node
        .descendants()
        .find(|n| n.kind() == SyntaxKind::UNION_TYPE)
    {
        let field_count = un
            .children()
            .filter(|n| n.kind() == SyntaxKind::STRUCT_MEMBER)
            .count();
        return Some(format!(
            "Union with {field_count} field{}",
            if field_count == 1 { "" } else { "s" }
        ));
    }
    if let Some(en) = typedef_node
        .descendants()
        .find(|n| n.kind() == SyntaxKind::ENUM_TYPE)
    {
        let count = en
            .children()
            .filter(|n| n.kind() == SyntaxKind::ENUM_VARIANT)
            .count();
        return Some(format!(
            "Enum with {count} variant{}",
            if count == 1 { "" } else { "s" }
        ));
    }
    None
}

fn format_subroutine_header(node: &SyntaxNode, _kw: SyntaxKind) -> Option<String> {
    // Emit tokens up to the first `;` terminating the function/task header.
    let mut tokens = Vec::new();
    let mut paren_depth = 0usize;
    for el in node.descendants_with_tokens() {
        let SyntaxElement::Token(tok) = el else {
            continue;
        };
        if tok.kind().is_trivia() {
            continue;
        }
        match tok.kind() {
            SyntaxKind::L_PAREN => paren_depth += 1,
            SyntaxKind::R_PAREN => paren_depth = paren_depth.saturating_sub(1),
            SyntaxKind::SEMICOLON if paren_depth == 0 => break,
            _ => {}
        }
        tokens.push(tok);
    }
    let cleaned = join_sv_tokens(&tokens);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn format_instantiation_header(inst_stmt: &SyntaxNode, inst_name: &str) -> Option<String> {
    let mut tokens = Vec::new();
    let mut paren_depth = 0usize;
    for el in inst_stmt.children_with_tokens() {
        match el {
            SyntaxElement::Node(child) if child.kind() == SyntaxKind::INSTANCE => break,
            SyntaxElement::Node(child) => {
                for inner in child.descendants_with_tokens() {
                    if let SyntaxElement::Token(tok) = inner
                        && !tok.kind().is_trivia()
                    {
                        tokens.push(tok);
                    }
                }
            }
            SyntaxElement::Token(tok) => {
                if tok.kind().is_trivia() {
                    continue;
                }
                match tok.kind() {
                    SyntaxKind::L_PAREN => paren_depth += 1,
                    SyntaxKind::R_PAREN => paren_depth = paren_depth.saturating_sub(1),
                    SyntaxKind::SEMICOLON if paren_depth == 0 => break,
                    _ => {}
                }
                tokens.push(tok);
            }
        }
    }
    let prefix = join_sv_tokens(&tokens);
    if prefix.is_empty() {
        return None;
    }
    Some(format!("{prefix} {inst_name}"))
}

fn format_class_header(class_node: &SyntaxNode) -> Option<String> {
    let mut tokens = Vec::new();
    for el in class_node.descendants_with_tokens() {
        let SyntaxElement::Token(tok) = el else {
            continue;
        };
        if tok.kind().is_trivia() {
            continue;
        }
        if tok.kind() == SyntaxKind::SEMICOLON {
            break;
        }
        tokens.push(tok);
    }
    let cleaned = join_sv_tokens(&tokens);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn summarize_interface_body(iface_node: &SyntaxNode) -> Option<String> {
    let mut modports = Vec::new();
    let mut signals = Vec::new();
    for child in iface_node.children() {
        match child.kind() {
            SyntaxKind::MODPORT_DECL => {
                for mp in child.children().filter(|n| n.kind() == SyntaxKind::MODPORT) {
                    if let Some(name) = first_ident_text(&mp) {
                        modports.push(name);
                    }
                }
            }
            SyntaxKind::VAR_DECL => {
                for decl in child
                    .children()
                    .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
                {
                    if let Some(name) = first_ident_text(&decl) {
                        signals.push(name);
                    }
                }
            }
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if !modports.is_empty() {
        parts.push(format!("Modports: {}", modports.join(", ")));
    }
    if !signals.is_empty() {
        let shown: Vec<&str> = signals.iter().take(8).map(String::as_str).collect();
        let more = if signals.len() > 8 { ", ..." } else { "" };
        parts.push(format!("Signals: {}{more}", shown.join(", ")));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn summarize_package_body(pkg_node: &SyntaxNode) -> Option<String> {
    let mut typedefs = 0usize;
    let mut params = 0usize;
    let mut funcs = 0usize;
    for child in pkg_node.children() {
        match child.kind() {
            SyntaxKind::TYPEDEF => typedefs += 1,
            SyntaxKind::PARAM_DECL => {
                params += child
                    .children()
                    .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
                    .count()
                    .max(1);
            }
            SyntaxKind::FUNCTION_DECL | SyntaxKind::TASK_DECL => funcs += 1,
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if typedefs > 0 {
        parts.push(format!(
            "{typedefs} typedef{}",
            if typedefs == 1 { "" } else { "s" }
        ));
    }
    if params > 0 {
        parts.push(format!(
            "{params} parameter{}",
            if params == 1 { "" } else { "s" }
        ));
    }
    if funcs > 0 {
        parts.push(format!(
            "{funcs} function/task{}",
            if funcs == 1 { "" } else { "s" }
        ));
    }
    (!parts.is_empty()).then(|| format!("Exports: {}", parts.join(", ")))
}

fn find_enclosing_typedef_name(tok: &astli::syntax::SyntaxToken) -> Option<String> {
    let typedef = find_ancestor(tok, SyntaxKind::TYPEDEF)?;
    typedef
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
        .last()
        .and_then(|decl| first_ident_text(&decl))
        .or_else(|| {
            let mut last_ident = None;
            for el in typedef.children_with_tokens() {
                let SyntaxElement::Token(t) = el else {
                    continue;
                };
                if matches!(t.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
                    last_ident = Some(t.text().trim().to_owned());
                }
            }
            last_ident
        })
}

fn first_ident_text(node: &SyntaxNode) -> Option<String> {
    node.children_with_tokens().find_map(|el| {
        let SyntaxElement::Token(tok) = el else {
            return None;
        };
        matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            .then(|| tok.text().trim().to_owned())
    })
}

fn clean_prefix_before_first_declarator(node: &SyntaxNode) -> String {
    let mut tokens = Vec::new();
    for el in node.children_with_tokens() {
        match el {
            SyntaxElement::Node(child) if child.kind() == SyntaxKind::DECLARATOR => break,
            SyntaxElement::Node(child) => {
                for inner in child.descendants_with_tokens() {
                    if let SyntaxElement::Token(tok) = inner
                        && !tok.kind().is_trivia()
                    {
                        tokens.push(tok);
                    }
                }
            }
            SyntaxElement::Token(tok) if !tok.kind().is_trivia() => {
                tokens.push(tok);
            }
            _ => {}
        }
    }
    join_sv_tokens(&tokens)
}

fn clean_sv_node(node: &SyntaxNode) -> String {
    let mut tokens = Vec::new();
    let mut brace_depth = 0usize;
    for el in node.descendants_with_tokens() {
        let SyntaxElement::Token(tok) = el else {
            continue;
        };
        if tok.kind().is_trivia() {
            continue;
        }
        match tok.kind() {
            SyntaxKind::L_BRACE => brace_depth += 1,
            SyntaxKind::R_BRACE => brace_depth = brace_depth.saturating_sub(1),
            SyntaxKind::SEMICOLON if brace_depth == 0 => continue,
            _ => {}
        }
        tokens.push(tok);
    }
    join_sv_tokens(&tokens)
}

fn clean_sv_directive(node: &SyntaxNode) -> String {
    let raw = node.text().to_string();
    raw.lines()
        .map(|line| line.trim().trim_end_matches('\\').trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn extract_macro_line(text: &str, offset: usize) -> Option<String> {
    let offset = offset.min(text.len());
    let start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let mut lines = Vec::new();
    let mut cur = start;
    while cur < text.len() {
        let end = text[cur..].find('\n').map_or(text.len(), |i| cur + i);
        let line = text[cur..end].trim_end_matches('\r');
        let continues = line.trim_end().ends_with('\\');
        lines.push(line.trim().trim_end_matches('\\').trim());
        cur = (end + 1).min(text.len());
        if !continues {
            break;
        }
    }
    let joined = lines
        .into_iter()
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!joined.is_empty()).then_some(joined)
}

fn join_sv_tokens(tokens: &[astli::syntax::SyntaxToken]) -> String {
    let mut out = String::new();
    let mut prev: Option<(SyntaxKind, TextSize)> = None;
    for tok in tokens {
        let kind = tok.kind();
        let text = tok.text().trim();
        if text.is_empty() {
            continue;
        }
        if let Some((prev_kind, prev_end)) = prev {
            let had_gap = prev_end < tok.text_range().start();
            let no_space_before = matches!(
                kind,
                SyntaxKind::R_PAREN
                    | SyntaxKind::R_BRACK
                    | SyntaxKind::COMMA
                    | SyntaxKind::SEMICOLON
                    | SyntaxKind::DOT
                    | SyntaxKind::COLON_COLON
                    | SyntaxKind::COLON
                    | SyntaxKind::L_BRACK
            ) || (!had_gap
                && (matches!(kind, SyntaxKind::MINUS | SyntaxKind::PLUS)
                    || text.starts_with('\'')));
            let no_space_after = matches!(
                prev_kind,
                SyntaxKind::L_PAREN
                    | SyntaxKind::L_BRACK
                    | SyntaxKind::DOT
                    | SyntaxKind::COLON_COLON
                    | SyntaxKind::COLON
                    | SyntaxKind::HASH
                    | SyntaxKind::APOSTROPHE_L_BRACE
            ) || (!had_gap
                && matches!(prev_kind, SyntaxKind::MINUS | SyntaxKind::PLUS));
            // Put space before `[` when preceded by a keyword/identifier (e.g. `logic [7:0]`),
            // but not after `]` or identifier in unpacked suffix when adjacent like `[7:0][3:0]`.
            let force_space_before_lbrack = kind == SyntaxKind::L_BRACK
                && (prev_kind.is_keyword()
                    || matches!(prev_kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT));
            let space_before_colon = kind == SyntaxKind::COLON && prev_kind == SyntaxKind::END_KW;
            let force_space_after_escaped = prev_kind == SyntaxKind::ESCAPED_IDENT;
            if (!no_space_before && !no_space_after)
                || force_space_before_lbrack
                || space_before_colon
                || force_space_after_escaped
            {
                out.push(' ');
            }
        }
        out.push_str(text);
        prev = Some((kind, tok.text_range().end()));
    }
    out
}

fn has_direction_prefix(text: &str) -> bool {
    matches!(
        text.split_whitespace().next(),
        Some("input" | "output" | "inout" | "ref")
    )
}

fn format_sv_bits(bits: &SvBits) -> String {
    if bits.bits.len() <= 64 {
        let mut raw = 0u64;
        for (i, &bit) in bits.bits.iter().enumerate() {
            if bit {
                raw |= 1u64 << i;
            }
        }
        if bits.signed && !bits.bits.is_empty() && *bits.bits.last().unwrap_or(&false) {
            let shift = 64 - bits.bits.len();
            let signed_val = ((raw << shift) as i64) >> shift;
            return signed_val.to_string();
        }
        return raw.to_string();
    }
    let width = bits.bits.len();
    let hex_digits = width.div_ceil(4);
    let mut hex = String::with_capacity(hex_digits);
    for chunk_idx in (0..hex_digits).rev() {
        let mut nibble = 0u8;
        for b in 0..4 {
            let idx = chunk_idx * 4 + b;
            if bits.bits.get(idx).copied().unwrap_or(false) {
                nibble |= 1 << b;
            }
        }
        let _ = write!(hex, "{nibble:X}");
    }
    format!("{width}'h{hex}")
}

fn format_sv_bits_detail(bits: &SvBits) -> String {
    let dec = format_sv_bits(bits);
    let width = bits.bits.len();
    if width == 0 || width > 64 {
        return dec;
    }
    let mut raw = 0u64;
    for (i, &bit) in bits.bits.iter().enumerate() {
        if bit {
            raw |= 1u64 << i;
        }
    }
    format!("{dec} ({width}'h{raw:x})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SvOptions, analyze};

    #[test]
    fn formats_clean_multiline_module_header_non_ansi_ports_params_and_typedefs() {
        let src = r#"package demo_pkg;
    typedef struct packed {
        logic       valid;
        logic [7:0] data;
    } pkt_t;
    localparam int DEPTH = 16;
endpackage

interface bus_if;
    logic valid;
    logic ready;
    modport master (output valid, input ready);
endinterface

module sub #(
    parameter int WIDTH = 8,
    parameter int COUNT = 4,
    parameter int EXTRA = 2
) (
    input  logic             clk,
    input  logic [WIDTH-1:0] din,
    output logic [WIDTH-1:0] dout,
    bus_if.master            bus
);
    localparam int HALF = WIDTH / 2;
    logic [HALF-1:0] inner_a, inner_b;
    assign dout = din;
endmodule
"#;
        let path = PathBuf::from("demo.sv");
        let sources = vec![SvSource {
            file: FileId(1),
            path: path.clone(),
            text: src.to_owned(),
        }];
        let analysis = analyze(&sources, &[], &SvOptions::default());

        // Module hover: clean multi-line header without body leakage.
        let mod_occ = analysis
            .occurrences
            .iter()
            .find(|o| o.decl && o.key == SvSymbolKey::Module("sub".into()))
            .expect("module sub decl");
        let mod_hover = format_sv_declaration_hover(
            &path,
            src,
            mod_occ.range,
            &mod_occ.key,
            &analysis.modules,
            &sources,
            &[],
            &[],
            &[],
        )
        .expect("module hover");
        assert!(
            mod_hover.line.starts_with("module sub #(\n"),
            "{}",
            mod_hover.line
        );
        assert!(
            mod_hover.line.contains("input logic clk"),
            "{}",
            mod_hover.line
        );
        assert!(
            !mod_hover.line.contains("assign dout"),
            "{}",
            mod_hover.line
        );

        // Localparam hover: shows evaluated value (HALF = 4).
        let half_pos = src.find("HALF").unwrap();
        let half_occ = analysis
            .occurrences
            .iter()
            .find(|o| o.decl && usize::from(o.range.start()) == half_pos)
            .expect("localparam HALF decl");
        let half_hover = format_sv_declaration_hover(
            &path,
            src,
            half_occ.range,
            &half_occ.key,
            &analysis.modules,
            &sources,
            &[],
            &[],
            &[],
        )
        .expect("HALF hover");
        assert!(
            half_hover.line.contains("localparam int HALF = WIDTH / 2"),
            "{}",
            half_hover.line
        );
        assert!(
            half_hover
                .detail
                .as_deref()
                .unwrap_or_default()
                .contains("4"),
            "{:?}",
            half_hover.detail
        );

        // Multi-declarator var (`inner_a, inner_b`): isolates `inner_b` and resolves 4-bit width.
        let inner_b_pos = src.find("inner_b").unwrap();
        let inner_b_occ = analysis
            .occurrences
            .iter()
            .find(|o| o.decl && usize::from(o.range.start()) == inner_b_pos)
            .expect("inner_b decl");
        let inner_b_hover = format_sv_declaration_hover(
            &path,
            src,
            inner_b_occ.range,
            &inner_b_occ.key,
            &analysis.modules,
            &sources,
            &[],
            &[],
            &[],
        )
        .expect("inner_b hover");
        assert_eq!(inner_b_hover.line, "logic [HALF-1:0] inner_b");
        assert!(
            inner_b_hover
                .detail
                .as_deref()
                .unwrap_or_default()
                .contains("4-bit"),
            "{:?}",
            inner_b_hover.detail
        );

        // Interface & Package hover.
        let iface_occ = analysis
            .occurrences
            .iter()
            .find(|o| o.decl && o.key == SvSymbolKey::Interface("bus_if".into()))
            .expect("bus_if decl");
        let iface_hover = format_sv_declaration_hover(
            &path,
            src,
            iface_occ.range,
            &iface_occ.key,
            &analysis.modules,
            &sources,
            &[],
            &[],
            &[],
        )
        .expect("bus_if hover");
        assert_eq!(iface_hover.line, "interface bus_if");
        assert!(
            iface_hover
                .detail
                .as_deref()
                .unwrap_or_default()
                .contains("master"),
            "{:?}",
            iface_hover.detail
        );

        let pkg_occ = analysis
            .occurrences
            .iter()
            .find(|o| o.decl && o.key == SvSymbolKey::Package("demo_pkg".into()))
            .expect("demo_pkg decl");
        let pkg_hover = format_sv_declaration_hover(
            &path,
            src,
            pkg_occ.range,
            &pkg_occ.key,
            &analysis.modules,
            &sources,
            &[],
            &[],
            &[],
        )
        .expect("demo_pkg hover");
        assert_eq!(pkg_hover.line, "package demo_pkg");
        assert!(
            pkg_hover
                .detail
                .as_deref()
                .unwrap_or_default()
                .contains("1 typedef"),
            "{:?}",
            pkg_hover.detail
        );
    }

    #[test]
    fn typedef_hover_preserves_nested_structs_and_concatenation_commas() {
        let src = r#"
package fmt_pkg;
    typedef struct packed {
        struct packed { logic [3:0] hi; logic [3:0] lo; } nested_pair;
        logic [7:0] payload_bytes;
        logic [15:0] checksum_word;
    } outer_pkt_t;

    typedef enum logic [1:0] {
        ST_ALPHA = {1'b0, 1'b0},
        ST_BETA  = {1'b0, 1'b1},
        ST_GAMMA = {1'b1, 1'b0},
        ST_DELTA = {1'b1, 1'b1}
    } concat_enum_t;
endpackage
"#;
        let path = PathBuf::from("fmt_pkg.sv");
        let sources = vec![SvSource {
            file: FileId(0),
            path: path.clone(),
            text: src.to_owned(),
        }];
        let analysis = analyze(&sources, &[], &SvOptions::default());

        let struct_occ = analysis
            .occurrences
            .iter()
            .find(|o| {
                o.decl
                    && matches!(o.key, SvSymbolKey::Local(_, _, crate::SvLocalKind::Struct))
                    && &src[usize::from(o.range.start())..usize::from(o.range.end())]
                        == "outer_pkt_t"
            })
            .expect("outer_pkt_t decl");
        let struct_hover = format_sv_declaration_hover(
            &path,
            src,
            struct_occ.range,
            &struct_occ.key,
            &analysis.modules,
            &sources,
            &[],
            &[],
            &[],
        )
        .expect("outer_pkt_t hover");
        assert!(
            struct_hover
                .line
                .contains("struct packed { logic [3:0] hi; logic [3:0] lo; } nested_pair;"),
            "nested struct must stay intact on one field line, got:\n{}",
            struct_hover.line
        );

        let enum_occ = analysis
            .occurrences
            .iter()
            .find(|o| {
                o.decl
                    && matches!(o.key, SvSymbolKey::Local(_, _, crate::SvLocalKind::Enum))
                    && &src[usize::from(o.range.start())..usize::from(o.range.end())]
                        == "concat_enum_t"
            })
            .expect("concat_enum_t decl");
        let enum_hover = format_sv_declaration_hover(
            &path,
            src,
            enum_occ.range,
            &enum_occ.key,
            &analysis.modules,
            &sources,
            &[],
            &[],
            &[],
        )
        .expect("concat_enum_t hover");
        assert!(
            enum_hover.line.contains("ST_ALPHA = { 1'b0, 1'b0 },")
                || enum_hover.line.contains("ST_ALPHA = {1'b0, 1'b0},"),
            "concatenation comma must NOT split enum member, got:\n{}",
            enum_hover.line
        );
    }
}
