use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use astli::{
    parse::SyntaxTree,
    syntax::{
        SyntaxKind, SyntaxNode, SyntaxToken,
        ast::{self, AstNode},
        tokenize,
    },
};

use crate::signals::is_syntactically_signed_type;

/// AST-extracted declarations, symbol references, and `` `include `` directives for a
/// Verilog/SystemVerilog component file (`.sv`, `.v`, `.svh`, `.vh`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SvComponentDeps {
    /// Names of `module`, `package`, and `interface` items declared in this file.
    pub declarations: Vec<String>,
    /// Referenced module, interface, and package names (instantiations, `import pkg::`,
    /// `pkg::sym` scoped paths, and interface port types).
    pub uses: HashSet<String>,
    /// Target paths referenced by `` `include "..." `` directives (ignoring comments/strings).
    pub includes: HashSet<String>,
}

/// Port direction for a Verilog/SystemVerilog component signature preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvComponentPortDirection {
    Input,
    Output,
    Inout,
    Ref,
    Interface,
}

/// Parameter entry for a Verilog/SystemVerilog component signature preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvComponentParam {
    pub name: String,
    pub default: Option<String>,
    pub type_label: Option<String>,
}

/// Port entry for a Verilog/SystemVerilog component signature preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvComponentPort {
    pub direction: SvComponentPortDirection,
    pub signed: bool,
    pub name: String,
    /// Compact type or dimension string (e.g. `"[WIDTH-1:0]"`, `"pkg::pkt_t"`,
    /// `"axi_if.master"`, `"struct packed { ... }"`), or `None` for a plain 1-bit scalar.
    pub type_or_width: Option<String>,
}

/// Primary module signature extracted from a Verilog/SystemVerilog component via `astli`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvComponentSignature {
    pub module_name: String,
    pub params: Vec<SvComponentParam>,
    pub ports: Vec<SvComponentPort>,
}

/// Extracts `module`/`package`/`interface` declarations, instantiations, `import pkg::`,
/// `pkg::sym` references, interface port types, and `` `include `` directives from SV/Verilog source.
pub fn extract_sv_component_deps(text: &str) -> SvComponentDeps {
    let mut deps = SvComponentDeps::default();
    let tree = SyntaxTree::parse(PathBuf::from("component.sv"), text.to_owned());
    let root = tree.root();

    if let Some(file) = ast::SourceFile::cast(root.clone()) {
        for item in file.items() {
            match item {
                ast::Item::ModuleDecl(module) => {
                    if let Some(name) = module.name().map(|t| clean_ident(&t))
                        && !name.is_empty()
                    {
                        deps.declarations.push(name);
                    }
                }
                ast::Item::PackageDecl(pkg) => {
                    if let Some(name) = pkg.name().map(|t| clean_ident(&t))
                        && !name.is_empty()
                    {
                        deps.declarations.push(name);
                    }
                }
                ast::Item::InterfaceDecl(iface) => {
                    if let Some(name) = iface.name().map(|t| clean_ident(&t))
                        && !name.is_empty()
                    {
                        deps.declarations.push(name);
                    }
                }
                _ => {}
            }
        }
    }

    // Collect instantiated modules/interfaces anywhere inside modules, interfaces, or generate blocks.
    for inst in root.descendants().filter_map(ast::Instantiation::cast) {
        if let Some(type_ref) = inst.type_ref()
            && let Some(name) = first_ident_text(type_ref.syntax())
        {
            deps.uses.insert(name);
        }
    }

    // Collect `import pkg::*;` and `import pkg::sym;` references.
    for imp in root.descendants().filter_map(ast::ImportDecl::cast) {
        let mut tokens = imp
            .syntax()
            .descendants_with_tokens()
            .filter_map(|el| el.into_token())
            .filter(|tok| !tok.kind().is_trivia())
            .peekable();
        while let Some(tok) = tokens.next() {
            if matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
                && tokens
                    .peek()
                    .is_some_and(|next| next.kind() == SyntaxKind::COLON_COLON)
            {
                let pkg = clean_ident(&tok);
                if !pkg.is_empty() {
                    deps.uses.insert(pkg);
                }
            }
        }
    }

    // Collect interface port references (`axi_if.master bus`, `axi_if bus`) on ANSI port lists.
    for port in root.descendants().filter_map(ast::Port::cast) {
        if let Some(iface_name) = extract_interface_port_type(&port) {
            deps.uses.insert(iface_name);
        }
    }

    // Scan token stream (which skips comments and string contents) for `pkg::sym` references
    // and `` `include "..." `` directives.
    let tokens: Vec<_> = tokenize(text)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    for i in 0..tokens.len() {
        let tok = &tokens[i];
        let tok_text = tok.text(text);
        if matches!(tok.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            && tokens
                .get(i + 1)
                .is_some_and(|next| next.kind == SyntaxKind::COLON_COLON)
        {
            let pkg = clean_text(tok_text);
            if !pkg.is_empty() {
                deps.uses.insert(pkg);
            }
        }
        // `` `include "path/to/header.svh" `` (either as one directive token or directive + string).
        if tok_text.starts_with('`') {
            let trimmed = tok_text.trim_start_matches('`').trim();
            if let Some(after_inc) = trimmed.strip_prefix("include")
                && after_inc.is_empty()
            {
                if let Some(next) = tokens.get(i + 1)
                    && let Some(path) = extract_quoted_path(next.text(text))
                {
                    deps.includes.insert(path);
                }
            } else if let Some(after_inc) = trimmed.strip_prefix("include")
                && after_inc.starts_with(|c: char| c.is_whitespace() || c == '"')
                && let Some(path) = extract_quoted_path(after_inc)
            {
                deps.includes.insert(path);
            }
        }
    }

    deps
}

/// Extracts the primary module signature (parameters and ports) from Verilog/SystemVerilog source
/// using `astli`'s CST parser.
pub fn extract_sv_component_signature(source: &str) -> Option<SvComponentSignature> {
    let tree = SyntaxTree::parse(PathBuf::from("component.sv"), source.to_owned());
    let file = ast::SourceFile::cast(tree.root().clone())?;
    let module = file.items().find_map(|item| match item {
        ast::Item::ModuleDecl(module) => Some(module),
        _ => None,
    })?;
    let module_name = module.name().map(|tok| clean_ident(&tok))?;
    if module_name.is_empty() {
        return None;
    }

    let mut params = Vec::new();
    let mut seen_params = HashSet::new();

    // 1. ANSI `#(...)` parameter port list (skipping `localparam`, carrying sticky
    //    `localparam`/`parameter`/`type`/data_type across comma-separated entries).
    let mut has_param_port_list = false;
    for child in module.syntax().children() {
        if child.kind() == SyntaxKind::PARAM_PORT_LIST {
            has_param_port_list = true;
            let mut prev_style: Option<ParamPortStyle> = None;
            for param_decl in child.children().filter_map(ast::ParamDecl::cast) {
                let style = collect_component_params(
                    &param_decl,
                    true,
                    prev_style.as_ref(),
                    &mut params,
                    &mut seen_params,
                );
                prev_style = Some(style);
            }
        }
    }

    // 2. Non-ANSI body `parameter` declarations (strictly excluding `localparam`, and per
    //    IEEE 1800-2017 §6.20.1 demoting body `parameter`s to local when `#(...)` is present).
    if !has_param_port_list {
        for item in module.items() {
            if let ast::Item::ParamDecl(param_decl) = item {
                collect_component_params(&param_decl, false, None, &mut params, &mut seen_params);
            }
        }
    }

    // 3. Ports (ANSI vs. non-ANSI).
    let ports = extract_module_ports(&module);

    Some(SvComponentSignature {
        module_name,
        params,
        ports,
    })
}

#[derive(Clone, Debug)]
struct ParamPortStyle {
    is_local: bool,
    is_type_param: bool,
    type_label: Option<String>,
}

fn collect_component_params(
    param_decl: &ast::ParamDecl,
    in_param_port_list: bool,
    previous: Option<&ParamPortStyle>,
    out: &mut Vec<SvComponentParam>,
    seen: &mut HashSet<String>,
) -> ParamPortStyle {
    let mut keyword = None;
    let mut explicit_type_kw = false;
    for tok in param_decl
        .syntax()
        .children_with_tokens()
        .filter_map(|el| el.into_token())
    {
        match tok.kind() {
            SyntaxKind::LOCALPARAM_KW | SyntaxKind::PARAMETER_KW | SyntaxKind::SPECPARAM_KW => {
                keyword = Some(tok.kind());
            }
            SyntaxKind::TYPE_KW => explicit_type_kw = true,
            _ => {}
        }
    }

    let is_local = match keyword {
        Some(SyntaxKind::LOCALPARAM_KW | SyntaxKind::SPECPARAM_KW) => true,
        Some(SyntaxKind::PARAMETER_KW) => false,
        Some(_) => true,
        None => {
            if in_param_port_list {
                previous.is_some_and(|prev| prev.is_local)
            } else {
                true
            }
        }
    };

    let explicit_data_type = param_decl
        .data_type()
        .map(|dt| normalize_sv_text(&dt.syntax().text().to_string()))
        .filter(|t| !t.is_empty());
    let written_type = explicit_type_kw || explicit_data_type.is_some();

    let (is_type_param, type_label) = if keyword.is_none() && !written_type {
        if let Some(prev) = previous {
            (prev.is_type_param, prev.type_label.clone())
        } else {
            (false, None)
        }
    } else if explicit_type_kw {
        (true, Some("type".to_owned()))
    } else {
        (false, explicit_data_type)
    };

    let style = ParamPortStyle {
        is_local,
        is_type_param,
        type_label: type_label.clone(),
    };

    if is_local || (!in_param_port_list && keyword != Some(SyntaxKind::PARAMETER_KW)) {
        return style;
    }

    for declarator in param_decl.declarators() {
        let Some(name_tok) = declarator.name() else {
            continue;
        };
        let name = clean_ident(&name_tok);
        if name.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        let default = extract_declarator_default(&declarator);
        out.push(SvComponentParam {
            name,
            default,
            type_label: type_label.clone(),
        });
    }
    style
}

fn extract_declarator_default(declarator: &ast::Declarator) -> Option<String> {
    let mut seen_eq = false;
    let mut pieces = Vec::new();
    for child in declarator.syntax().children_with_tokens() {
        if !seen_eq {
            if child.kind() == SyntaxKind::EQ {
                seen_eq = true;
            }
            continue;
        }
        match child {
            astli::syntax::SyntaxElement::Node(node) => {
                pieces.push(node.text().to_string());
            }
            astli::syntax::SyntaxElement::Token(tok) => {
                if !tok.kind().is_trivia() {
                    pieces.push(tok.text().to_owned());
                }
            }
        }
    }
    let joined = normalize_sv_text(&pieces.join(" "));
    (!joined.is_empty()).then_some(joined)
}

pub(crate) fn extract_module_ports(module: &ast::ModuleDecl) -> Vec<SvComponentPort> {
    let Some(port_list) = module.port_list() else {
        return Vec::new();
    };
    let ast_ports: Vec<ast::Port> = port_list.ports().collect();
    if ast_ports.is_empty() {
        return Vec::new();
    }

    let is_non_ansi = is_non_ansi_ports(module, &ast_ports);
    if is_non_ansi {
        let port_order: Vec<String> = ast_ports
            .iter()
            .filter_map(|port| {
                port.declarator()
                    .and_then(|d| d.name())
                    .or_else(|| last_ident_token(port.syntax()))
                    .map(|t| clean_ident(&t))
            })
            .filter(|n| !n.is_empty())
            .collect();
        return extract_non_ansi_ports(module, &port_order);
    }

    let mut ports = Vec::new();
    let mut current_dir: Option<SvComponentPortDirection> = None;
    let mut current_signed = false;
    let mut current_base_type: Option<String> = None;

    for port in &ast_ports {
        let explicit_dir = explicit_port_direction(port.syntax());
        let data_type = port.data_type();
        let declarator = port.declarator();

        // Check for interface port (`axi_if.master bus`, `axi_if bus`, `interface.mp bus`).
        if explicit_dir.is_none()
            && let Some(iface) = parse_interface_port(port)
        {
            let formatted_type = iface.formatted_type();
            current_dir = Some(SvComponentPortDirection::Interface);
            current_signed = false;
            current_base_type = Some(iface.base_type);
            ports.push(SvComponentPort {
                direction: SvComponentPortDirection::Interface,
                signed: false,
                name: iface.name,
                type_or_width: Some(formatted_type),
            });
            continue;
        }

        let Some(name_tok) = declarator
            .as_ref()
            .and_then(|d| d.name())
            .or_else(|| last_ident_token(port.syntax()))
        else {
            continue;
        };
        let name = clean_ident(&name_tok);
        if name.is_empty() {
            continue;
        }

        let dir = if let Some(dir) = explicit_dir {
            current_dir = Some(dir);
            if data_type.is_none() {
                // Explicit direction with no data type resets inherited type/signedness
                // unless the port node itself contains explicit `signed` or packed ranges.
                let (signed, ty) = format_port_type_from_node(port.syntax(), None);
                current_signed = signed;
                current_base_type = ty;
            }
            dir
        } else if let Some(dir) = current_dir {
            dir
        } else {
            SvComponentPortDirection::Input
        };

        if let Some(dt) = data_type.as_ref() {
            let (signed, ty) = format_port_type_from_node(port.syntax(), Some(dt));
            current_signed = signed;
            current_base_type = ty;
        } else if explicit_dir.is_none() {
            // Inherit `current_signed` and `current_base_type` on comma-separated ANSI ports
            // (`input logic signed [WIDTH-1:0] a, b`).
        }

        let unpacked = declarator
            .as_ref()
            .map(format_unpacked_dims)
            .unwrap_or_default();
        let type_or_width = combine_type_and_unpacked(current_base_type.as_deref(), &unpacked);

        ports.push(SvComponentPort {
            direction: dir,
            signed: current_signed,
            name,
            type_or_width,
        });
    }

    ports
}

fn is_non_ansi_ports(module: &ast::ModuleDecl, ast_ports: &[ast::Port]) -> bool {
    let any_ansi_dir_or_type = ast_ports.iter().any(|port| {
        explicit_port_direction(port.syntax()).is_some()
            || port.data_type().is_some()
            || parse_interface_port(port).is_some()
    });
    if any_ansi_dir_or_type {
        return false;
    }
    module
        .items()
        .any(|item| matches!(item, ast::Item::PortDecl(_)))
}

fn extract_non_ansi_ports(module: &ast::ModuleDecl, port_order: &[String]) -> Vec<SvComponentPort> {
    let mut by_name: HashMap<String, SvComponentPort> = HashMap::new();
    let mut found = Vec::new();

    for item in module.items() {
        let ast::Item::PortDecl(port_decl) = item else {
            continue;
        };
        let Some(direction) = explicit_port_direction(port_decl.syntax()) else {
            continue;
        };
        let (signed, base_type) =
            format_port_type_from_node(port_decl.syntax(), port_decl.data_type().as_ref());

        for declarator in port_decl.declarators() {
            let Some(name_tok) = declarator.name() else {
                continue;
            };
            let name = clean_ident(&name_tok);
            if name.is_empty() {
                continue;
            }
            let unpacked = format_unpacked_dims(&declarator);
            let type_or_width = combine_type_and_unpacked(base_type.as_deref(), &unpacked);
            let port = SvComponentPort {
                direction,
                signed,
                name: name.clone(),
                type_or_width,
            };
            by_name.entry(name).or_insert_with(|| port.clone());
            found.push(port);
        }
    }

    if port_order.is_empty() {
        return found;
    }
    let mut ordered = Vec::new();
    for name in port_order {
        if let Some(port) = by_name.get(name) {
            ordered.push(port.clone());
        }
    }
    ordered
}

fn explicit_port_direction(node: &SyntaxNode) -> Option<SvComponentPortDirection> {
    for tok in node.children_with_tokens().filter_map(|el| el.into_token()) {
        match tok.kind() {
            SyntaxKind::INPUT_KW => return Some(SvComponentPortDirection::Input),
            SyntaxKind::OUTPUT_KW => return Some(SvComponentPortDirection::Output),
            SyntaxKind::INOUT_KW => return Some(SvComponentPortDirection::Inout),
            SyntaxKind::REF_KW => return Some(SvComponentPortDirection::Ref),
            _ => {}
        }
    }
    None
}

struct ParsedInterfacePort {
    iface_name: String,
    base_type: String,
    name: String,
    dims: String,
}

impl ParsedInterfacePort {
    fn formatted_type(&self) -> String {
        if self.dims.is_empty() {
            self.base_type.clone()
        } else {
            format!("{} {}", self.base_type, self.dims)
        }
    }
}

fn extract_interface_port_type(port: &ast::Port) -> Option<String> {
    if explicit_port_direction(port.syntax()).is_some() {
        return None;
    }
    let parsed = parse_interface_port(port)?;
    if parsed.iface_name.is_empty() || parsed.iface_name == "interface" {
        return None;
    }
    Some(parsed.iface_name)
}

fn parse_interface_port(port: &ast::Port) -> Option<ParsedInterfacePort> {
    if explicit_port_direction(port.syntax()).is_some() {
        return None;
    }
    let tokens: Vec<SyntaxToken> = port
        .syntax()
        .descendants_with_tokens()
        .filter_map(|el| el.into_token())
        .filter(|tok| !tok.kind().is_trivia())
        .collect();
    if tokens.len() < 2 {
        return None;
    }
    // Check for `interface [.modport] name` or `iface_type.modport name` or `iface_type name`
    // (making sure we don't confuse comma-inherited bare names like `a, b`).
    let first = &tokens[0];
    let is_iface_kw = first.kind() == SyntaxKind::INTERFACE_KW;
    let is_ident = matches!(first.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT);
    if !is_iface_kw && !is_ident {
        return None;
    }

    // Pattern 1: `<iface>.<modport> <name> [dims...]`
    if tokens.len() >= 4
        && tokens[1].kind() == SyntaxKind::DOT
        && matches!(
            tokens[2].kind(),
            SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT
        )
        && matches!(
            tokens[3].kind(),
            SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT
        )
    {
        let iface = clean_ident(first);
        let modport = clean_ident(&tokens[2]);
        let name = clean_ident(&tokens[3]);
        let dims = format_trailing_bracket_dims(&tokens[4..]);
        let base_type = format!("{iface}.{modport}");
        return Some(ParsedInterfacePort {
            iface_name: iface,
            base_type,
            name,
            dims,
        });
    }

    // Pattern 2: `interface <name> [dims...]` or `<iface_type> <name> [dims...]`
    // Note: without full semantic lookup, an unqualified `ident ident` port item without a
    // direction keyword (e.g., an unqualified typedef continuation like `input pkt_t a, pkt_t b`)
    // is syntactically indistinguishable from an interface port and is classified as Interface.
    if matches!(
        tokens[1].kind(),
        SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT
    ) && !tokens.iter().any(|t| t.kind() == SyntaxKind::COLON_COLON)
    {
        let iface = clean_ident(first);
        let name = clean_ident(&tokens[1]);
        let dims = format_trailing_bracket_dims(&tokens[2..]);
        return Some(ParsedInterfacePort {
            base_type: iface.clone(),
            iface_name: iface,
            name,
            dims,
        });
    }

    None
}

fn format_trailing_bracket_dims(tokens: &[astli::syntax::SyntaxToken]) -> String {
    if tokens.first().map(|t| t.kind()) != Some(SyntaxKind::L_BRACK) {
        return String::new();
    }
    let mut raw = String::new();
    let mut depth = 0usize;
    for tok in tokens {
        match tok.kind() {
            SyntaxKind::L_BRACK => {
                depth += 1;
                raw.push('[');
            }
            SyntaxKind::R_BRACK if depth > 0 => {
                depth -= 1;
                raw.push(']');
            }
            _ if depth > 0 => {
                raw.push_str(tok.text());
                raw.push(' ');
            }
            _ => break,
        }
    }
    compact_dimensions(&raw)
}

fn format_port_type_from_node(
    owner: &SyntaxNode,
    data_type: Option<&ast::DataType>,
) -> (bool, Option<String>) {
    let raw_ty = data_type
        .map(|dt| dt.syntax().text().to_string())
        .unwrap_or_else(|| {
            // Non-ANSI/Verilog-style `input signed [7:0] a;` may place `signed` and `[7:0]`
            // directly as tokens/children on the port node without a DataType wrapper.
            let mut buf = String::new();
            for el in owner.children_with_tokens() {
                match el {
                    astli::syntax::SyntaxElement::Node(n) if n.kind() != SyntaxKind::DECLARATOR => {
                        buf.push_str(&n.text().to_string());
                        buf.push(' ');
                    }
                    astli::syntax::SyntaxElement::Token(t)
                        if !t.kind().is_trivia()
                            && !matches!(
                                t.kind(),
                                SyntaxKind::INPUT_KW
                                    | SyntaxKind::OUTPUT_KW
                                    | SyntaxKind::INOUT_KW
                                    | SyntaxKind::REF_KW
                                    | SyntaxKind::SEMICOLON
                                    | SyntaxKind::COMMA
                            ) =>
                    {
                        buf.push_str(t.text());
                        buf.push(' ');
                    }
                    _ => {}
                }
            }
            buf
        });

    let normalized = normalize_sv_text(&raw_ty);
    if normalized.is_empty() {
        return (false, None);
    }

    let signed = is_syntactically_signed_type(&normalized);

    // Strip leading net/variable qualifiers (`wire`, `reg`, `logic`, `bit`, `var`, `tri`,
    // `signed`, `unsigned`) so `logic signed [WIDTH-1:0]` formats cleanly as `"[WIDTH-1:0]"`,
    // while typedefs (`pkt_t`), package types (`pkg::pkt_t`), integer types (`int`),
    // and inline structs/enums (`struct packed { ... }`) are preserved verbatim!
    let tokens: Vec<_> = tokenize(&normalized)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();

    if tokens.is_empty() {
        return (signed, None);
    }

    // Inline `struct` / `union` / `enum`: produce a concise summary preserving header + trailing dims.
    if matches!(
        tokens[0].kind,
        SyntaxKind::STRUCT_KW | SyntaxKind::UNION_KW | SyntaxKind::ENUM_KW
    ) {
        let summary = summarize_aggregate_type(&normalized);
        return (signed, Some(summary));
    }

    // Check if the type is a plain vector/scalar (`logic`/`wire`/`reg`/`bit`/`var`/`tri` + optional dims).
    let mut idx = 0usize;
    while idx < tokens.len()
        && matches!(
            tokens[idx].kind,
            SyntaxKind::VAR_KW
                | SyntaxKind::WIRE_KW
                | SyntaxKind::REG_KW
                | SyntaxKind::LOGIC_KW
                | SyntaxKind::BIT_KW
                | SyntaxKind::TRI_KW
                | SyntaxKind::SIGNED_KW
                | SyntaxKind::UNSIGNED_KW
        )
    {
        idx += 1;
    }

    if idx == tokens.len() {
        // Plain 1-bit scalar (`logic`, `wire`, `reg`, `logic signed`, etc.).
        return (signed, None);
    }

    if tokens[idx].kind == SyntaxKind::L_BRACK {
        // Packed vector dimensions (`[WIDTH-1:0]`, `[3:0][7:0]`).
        let start = tokens[idx].start as usize;
        let dims = compact_dimensions(&normalized[start..]);
        return (signed, (!dims.is_empty()).then_some(dims));
    }

    // Named type (`int`, `byte`, `pkt_t`, `pkg::pkt_t`, `pkg::pkt_t [3:0]`):
    // strip leading `signed`/`unsigned`/`wire`/`var` already accounted for in `signed`,
    // but keep `unsigned` on implicitly-signed integer atom types (`int unsigned`, `byte unsigned`, etc.)
    // so the displayed type does not falsely imply signedness.
    let start = tokens[idx].start as usize;
    let rest = normalized[start..].trim();
    let keep_unsigned = !signed
        && matches!(
            tokens[idx].kind,
            SyntaxKind::BYTE_KW
                | SyntaxKind::SHORTINT_KW
                | SyntaxKind::INT_KW
                | SyntaxKind::INTEGER_KW
                | SyntaxKind::LONGINT_KW
        );
    let cleaned = strip_trailing_signing_modifier(rest, keep_unsigned);
    (signed, (!cleaned.is_empty()).then_some(cleaned))
}

fn summarize_aggregate_type(normalized: &str) -> String {
    let Some(open_brace) = normalized.find('{') else {
        return normalized.to_owned();
    };
    let Some(close_brace) = normalized.rfind('}') else {
        return normalized.to_owned();
    };
    let prefix = normalized[..open_brace].trim();
    let suffix = compact_dimensions(normalized[close_brace + 1..].trim());
    if suffix.is_empty() {
        format!("{prefix} {{ ... }}")
    } else {
        format!("{prefix} {{ ... }} {suffix}")
    }
}

fn strip_trailing_signing_modifier(ty: &str, keep_unsigned: bool) -> String {
    let mut parts = Vec::new();
    let mut in_brackets = 0usize;
    let mut token_start: Option<usize> = None;
    let bytes = ty.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'[' {
            if let Some(start) = token_start.take() {
                parts.push((&ty[start..i], in_brackets == 0));
            }
            in_brackets += 1;
            parts.push(("[", false));
        } else if b == b']' {
            if let Some(start) = token_start.take() {
                parts.push((&ty[start..i], false));
            }
            in_brackets = in_brackets.saturating_sub(1);
            parts.push(("]", false));
        } else if b.is_ascii_whitespace() {
            if let Some(start) = token_start.take() {
                parts.push((&ty[start..i], in_brackets == 0));
            }
        } else if token_start.is_none() {
            token_start = Some(i);
        }
    }
    if let Some(start) = token_start {
        parts.push((&ty[start..], in_brackets == 0));
    }

    let mut out = String::new();
    for (part, top_level) in parts {
        if top_level && (part == "signed" || (part == "unsigned" && !keep_unsigned)) {
            continue;
        }
        if !out.is_empty() && part != "]" && !out.ends_with('[') && !out.ends_with("::") {
            if part == "[" && out.ends_with(']') {
                // Keep `[A][B]` adjacent.
            } else {
                out.push(' ');
            }
        }
        out.push_str(part);
    }
    compact_bracket_spaces(&out)
}

fn format_unpacked_dims(declarator: &ast::Declarator) -> String {
    let mut dims = String::new();
    for child in declarator.syntax().children() {
        if child.kind() == SyntaxKind::DIMENSION {
            dims.push_str(&compact_dimensions(&normalize_sv_text(
                &child.text().to_string(),
            )));
        }
    }
    dims
}

fn combine_type_and_unpacked(base: Option<&str>, unpacked: &str) -> Option<String> {
    match (base, unpacked.is_empty()) {
        (Some(base), true) => Some(base.to_owned()),
        (Some(base), false) => {
            if base.ends_with(']') {
                Some(format!("{base}{unpacked}"))
            } else {
                Some(format!("{base} {unpacked}"))
            }
        }
        (None, true) => None,
        (None, false) => Some(unpacked.to_owned()),
    }
}

fn compact_dimensions(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if !ch.is_whitespace() {
            out.push(ch);
        }
    }
    out
}

fn compact_bracket_spaces(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut depth = 0usize;
    for ch in raw.chars() {
        if ch == '[' {
            depth += 1;
            out.push(ch);
        } else if ch == ']' {
            depth = depth.saturating_sub(1);
            out.push(ch);
        } else if ch.is_whitespace() && depth > 0 {
            continue;
        } else {
            out.push(ch);
        }
    }
    out
}

fn normalize_sv_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_whitespace = false;
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut in_string = false;

    while i < bytes.len() {
        if in_string {
            let ch = raw[i..].chars().next().unwrap();
            out.push(ch);
            if ch == '\\' && i + 1 < bytes.len() {
                i += ch.len_utf8();
                let esc = raw[i..].chars().next().unwrap();
                out.push(esc);
                i += esc.len_utf8();
                continue;
            }
            if ch == '"' {
                in_string = false;
            }
            i += ch.len_utf8();
            continue;
        }
        if bytes[i..].starts_with(b"//") {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            in_whitespace = true;
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            i += 2;
            while i + 1 < bytes.len() && !bytes[i..].starts_with(b"*/") {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            in_whitespace = true;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        if ch == '"' {
            if in_whitespace && !out.is_empty() {
                out.push(' ');
            }
            in_whitespace = false;
            in_string = true;
            out.push(ch);
        } else if ch.is_whitespace() {
            in_whitespace = true;
        } else {
            if in_whitespace && !out.is_empty() {
                out.push(' ');
            }
            in_whitespace = false;
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    out.trim().to_owned()
}

fn first_ident_text(node: &SyntaxNode) -> Option<String> {
    node.descendants_with_tokens()
        .filter_map(|el| el.into_token())
        .find(|tok| matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT))
        .map(|tok| clean_ident(&tok))
        .filter(|name| !name.is_empty())
}

fn last_ident_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|el| el.into_token())
        .filter(|tok| matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT))
        .last()
}

fn clean_ident(tok: &SyntaxToken) -> String {
    clean_text(tok.text())
}

fn clean_text(raw: &str) -> String {
    raw.trim()
        .strip_prefix('\\')
        .unwrap_or(raw.trim())
        .to_owned()
}

fn extract_quoted_path(text: &str) -> Option<String> {
    let start = text.find('"')? + 1;
    let rest = &text[start..];
    let end = rest.find('"')?;
    let path = rest[..end].trim().replace('\\', "/");
    (!path.is_empty()).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::{
        SvComponentPortDirection, extract_sv_component_deps, extract_sv_component_signature,
    };

    #[test]
    fn extracts_deps_for_modules_packages_interfaces_imports_and_includes() {
        let text = r#"
            `include "common/defs.svh"
            // `include "commented.svh"
            package bus_pkg;
                import base_pkg::*;
                typedef logic [7:0] byte_t;
            endpackage

            interface axi_if;
                logic valid;
                modport master (output valid);
            endinterface

            module wrapper #(parameter int W = helper_pkg::WIDTH) (
                input logic clk,
                axi_if.master bus,
                bare_if bare_arr [3:0]
            );
                import other_pkg::MY_CONST;
                logic [7:0] local_sig;
                child_instance child_i();
                parameterized #(.WIDTH(W)) parameterized_i();
                // comment_fake comment_instance();
                /* block_fake block_instance(); */
                initial $display("escaped \" quote string_fake string_instance()");
            endmodule
        "#;

        let deps = extract_sv_component_deps(text);
        assert_eq!(deps.declarations, vec!["bus_pkg", "axi_if", "wrapper"]);
        assert!(deps.uses.contains("base_pkg"));
        assert!(deps.uses.contains("helper_pkg"));
        assert!(deps.uses.contains("other_pkg"));
        assert!(deps.uses.contains("axi_if"));
        assert!(deps.uses.contains("bare_if"));
        assert!(!deps.uses.contains("bare_if [3:0]"));
        assert!(deps.uses.contains("child_instance"));
        assert!(deps.uses.contains("parameterized"));
        assert!(!deps.uses.contains("local_sig"));
        assert!(!deps.uses.contains("comment_fake"));
        assert!(!deps.uses.contains("block_fake"));
        assert!(!deps.uses.contains("string_fake"));
        assert!(deps.includes.contains("common/defs.svh"));
        assert!(!deps.includes.contains("commented.svh"));
    }

    #[test]
    fn extracts_signature_for_typedefs_pkg_structs_interfaces_and_ref_ports() {
        let src = r#"
            module bus_bridge #(
                parameter int WIDTH = 16,
                parameter type DATA_T = logic [7:0],
                localparam int INTERNAL_ONLY = 4
            ) (
                input  logic clk, rst,
                input  bus_pkg::pkt_t req,
                input  struct packed { logic [7:0] a; logic [7:0] b; } pair_in,
                output logic signed [WIDTH-1:0] result,
                inout  wire [7:0] gpio,
                ref    logic [3:0] shared_buf,
                input  int unsigned count,
                axi_if.master m_axi [3:0], m_axi_single
            );
            endmodule
        "#;

        let sig = extract_sv_component_signature(src).expect("signature");
        assert_eq!(sig.module_name, "bus_bridge");
        assert_eq!(sig.params.len(), 2);
        assert_eq!(sig.params[0].name, "WIDTH");
        assert_eq!(sig.params[0].default.as_deref(), Some("16"));
        assert_eq!(sig.params[1].name, "DATA_T");
        assert_eq!(sig.params[1].type_label.as_deref(), Some("type"));
        assert_eq!(sig.params[1].default.as_deref(), Some("logic [7:0]"));

        assert_eq!(sig.ports.len(), 10);
        assert_eq!(sig.ports[0].name, "clk");
        assert_eq!(sig.ports[0].type_or_width, None);
        assert_eq!(sig.ports[1].name, "rst");
        assert_eq!(sig.ports[1].direction, SvComponentPortDirection::Input);
        assert_eq!(sig.ports[2].name, "req");
        assert_eq!(
            sig.ports[2].type_or_width.as_deref(),
            Some("bus_pkg::pkt_t")
        );
        assert_eq!(sig.ports[3].name, "pair_in");
        assert_eq!(
            sig.ports[3].type_or_width.as_deref(),
            Some("struct packed { ... }")
        );
        assert!(!sig.ports[3].signed);
        assert_eq!(sig.ports[4].name, "result");
        assert!(sig.ports[4].signed);
        assert_eq!(sig.ports[4].type_or_width.as_deref(), Some("[WIDTH-1:0]"));
        assert_eq!(sig.ports[5].direction, SvComponentPortDirection::Inout);
        assert_eq!(sig.ports[6].name, "shared_buf");
        assert_eq!(sig.ports[6].direction, SvComponentPortDirection::Ref);
        assert_eq!(sig.ports[6].type_or_width.as_deref(), Some("[3:0]"));
        assert_eq!(sig.ports[7].name, "count");
        assert!(!sig.ports[7].signed);
        assert_eq!(sig.ports[7].type_or_width.as_deref(), Some("int unsigned"));
        assert_eq!(sig.ports[8].name, "m_axi");
        assert_eq!(sig.ports[8].direction, SvComponentPortDirection::Interface);
        assert_eq!(
            sig.ports[8].type_or_width.as_deref(),
            Some("axi_if.master [3:0]")
        );
        assert_eq!(sig.ports[9].name, "m_axi_single");
        assert_eq!(sig.ports[9].direction, SvComponentPortDirection::Interface);
        assert_eq!(sig.ports[9].type_or_width.as_deref(), Some("axi_if.master"));
    }

    #[test]
    fn extracts_non_ansi_verilog_signature_in_port_header_order() {
        let src = r#"
            module legacy_ram #(
                parameter WIDTH = 8,
                parameter ENTRIES = 16
            ) (clk, address, read_data, write_data, write_enable);
                localparam DEPTH = ENTRIES;
                input clk;
                input [$clog2(ENTRIES)-1:0] address;
                input [WIDTH-1:0] write_data;
                input write_enable;
                output reg [WIDTH-1:0] read_data;
            endmodule
        "#;
        let sig = extract_sv_component_signature(src).expect("non-ANSI signature");
        assert_eq!(sig.module_name, "legacy_ram");
        assert_eq!(sig.params.len(), 2);
        let names: Vec<&str> = sig.ports.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["clk", "address", "read_data", "write_data", "write_enable"]
        );
        assert_eq!(
            sig.ports[1].type_or_width.as_deref(),
            Some("[$clog2(ENTRIES)-1:0]")
        );
        assert_eq!(sig.ports[2].direction, SvComponentPortDirection::Output);
        assert_eq!(sig.ports[2].type_or_width.as_deref(), Some("[WIDTH-1:0]"));
    }

    #[test]
    fn param_port_list_carries_sticky_localparam_and_type_keywords() {
        let src = r#"
            module sticky_params #(
                localparam A = 1,
                B = 2,
                int C = 3,
                parameter type T = logic [7:0],
                U = int,
                int W = 16,
                H = 8
            ) (
                input logic clk
            );
                parameter BODY_DEMOTED = 42;
            endmodule
        "#;
        let sig = extract_sv_component_signature(src).expect("signature");
        let got: Vec<(&str, Option<&str>, Option<&str>)> = sig
            .params
            .iter()
            .map(|p| {
                (
                    p.name.as_str(),
                    p.type_label.as_deref(),
                    p.default.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("T", Some("type"), Some("logic [7:0]")),
                ("U", Some("type"), Some("int")),
                ("W", Some("int"), Some("16")),
                ("H", Some("int"), Some("8")),
            ]
        );
    }
}
