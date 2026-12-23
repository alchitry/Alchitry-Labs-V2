use std::path::Path;

use lucid_syntax::{SyntaxKind, ast};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PortDirection {
    Input,
    Output,
    Inout,
}

impl PortDirection {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
            Self::Inout => "inout",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModuleParam {
    pub(crate) name: String,
    pub(crate) default: Option<String>,
    pub(crate) required: bool,
    pub(crate) constraint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModulePort {
    pub(crate) direction: PortDirection,
    pub(crate) signed: bool,
    pub(crate) name: String,
    pub(crate) width: Option<String>,
}

impl ModulePort {
    pub(crate) fn formatted_type(&self) -> String {
        match (self.signed, self.width.as_deref()) {
            (true, Some(width)) => format!("signed {width}"),
            (true, None) => "signed 1".to_owned(),
            (false, Some(width)) => width.to_owned(),
            (false, None) => "1".to_owned(),
        }
    }

    pub(crate) fn formatted_name_with_width(&self) -> String {
        match self.width.as_deref() {
            Some(width) => format!("{}{width}", self.name),
            None => self.name.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModuleSignature {
    pub(crate) module_name: String,
    pub(crate) params: Vec<ModuleParam>,
    pub(crate) ports: Vec<ModulePort>,
}

/// Parses a component's primary module signature from its source code.
///
/// Supports Lucid (`.luc`) via `lucid_syntax` and Verilog / SystemVerilog
/// (`.v`, `.sv`) via a lightweight header parser. Non-module files (such as
/// `.acf` constraint files or global-only `.luc` files) return `None`.
pub(crate) fn parse_component_signature(file_path: &str, source: &str) -> Option<ModuleSignature> {
    let extension = Path::new(file_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    match extension.as_deref() {
        Some("luc") => parse_lucid_signature(source),
        Some("v" | "sv") => parse_verilog_signature(source),
        _ => None,
    }
}

/// Generates a clean, ready-to-paste Lucid v2 instantiation snippet for a parsed module.
pub(crate) fn generate_lucid_instantiation(signature: &ModuleSignature) -> String {
    let instance_name = suggested_instance_name(&signature.module_name);
    let mut inline_items = Vec::new();

    for param in &signature.params {
        let value = param.default.as_deref().unwrap_or("0");
        inline_items.push(format!("#{}({value})", param.name));
    }

    let mut remaining_inputs = Vec::new();
    let mut remaining_outputs = Vec::new();
    for port in &signature.ports {
        if port.direction == PortDirection::Inout || is_inline_connection_port(port) {
            inline_items.push(format!(".{}({})", port.name, port.name));
        } else {
            let entry = port.formatted_name_with_width();
            match port.direction {
                PortDirection::Input => remaining_inputs.push(entry),
                PortDirection::Output => remaining_outputs.push(entry),
                PortDirection::Inout => unreachable!(),
            }
        }
    }

    let mut lines = Vec::new();
    if inline_items.is_empty() {
        lines.push(format!("{} {instance_name}", signature.module_name));
    } else {
        let single_line = format!(
            "{} {instance_name} ({})",
            signature.module_name,
            inline_items.join(", ")
        );
        if inline_items.len() <= 4 && single_line.len() <= 90 {
            lines.push(single_line);
        } else {
            lines.push(format!("{} {instance_name} (", signature.module_name));
            for (index, item) in inline_items.iter().enumerate() {
                let suffix = if index + 1 < inline_items.len() {
                    ","
                } else {
                    ""
                };
                lines.push(format!("    {item}{suffix}"));
            }
            lines.push(")".to_owned());
        }
    }

    if !remaining_inputs.is_empty() {
        lines.push(format!("// Inputs: {}", remaining_inputs.join(", ")));
    }
    if !remaining_outputs.is_empty() {
        lines.push(format!("// Outputs: {}", remaining_outputs.join(", ")));
    }

    lines.join("\n")
}

fn suggested_instance_name(module_name: &str) -> String {
    let normalized = module_name.to_ascii_lowercase();
    if normalized.is_empty() {
        return "inst".to_owned();
    }
    if normalized.starts_with("my_") {
        return normalized;
    }
    if normalized
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase())
    {
        format!("my_{normalized}")
    } else {
        format!("inst_{normalized}")
    }
}

fn is_inline_connection_port(port: &ModulePort) -> bool {
    if port.direction != PortDirection::Input {
        return false;
    }
    matches!(
        port.name.as_str(),
        "clk"
            | "rst"
            | "rst_n"
            | "wclk"
            | "rclk"
            | "pclk"
            | "pclkx5"
            | "clkx5"
            | "ioclk"
            | "refclk"
            | "sys_clk"
            | "clk_ref"
            | "ft_clk"
    )
}

fn parse_lucid_signature(source: &str) -> Option<ModuleSignature> {
    let parsed = lucid_syntax::parse(source);
    let tree = parsed.tree();
    let module = tree.items().find_map(|item| match item {
        ast::Item::Module(module) => Some(module),
        ast::Item::Global(_) => None,
    })?;
    let module_name = module.name()?.text();
    if module_name.is_empty() {
        return None;
    }

    let mut params = Vec::new();
    if let Some(param_list) = module.param_list() {
        for param in param_list.params() {
            let Some(name) = param.name().map(|name| name.text()) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let (default, required) = match param.default() {
                Some(param_default) => {
                    let is_test_default =
                        ast::support::token(param_default.syntax(), SyntaxKind::TILDE).is_some();
                    let expr_text = param_default
                        .expr()
                        .map(|expr| clean_syntax_text(expr.syntax().text().to_string()));
                    (expr_text, is_test_default)
                }
                None => (None, true),
            };
            let constraint = param
                .constraint()
                .and_then(|constraint| constraint.expr())
                .map(|expr| clean_syntax_text(expr.syntax().text().to_string()));
            params.push(ModuleParam {
                name,
                default,
                required,
                constraint,
            });
        }
    }

    let mut ports = Vec::new();
    if let Some(port_list) = module.port_list() {
        for port in port_list.ports() {
            let Some(direction_token) = port.direction().and_then(|dir| dir.token()) else {
                continue;
            };
            let direction = match direction_token.kind() {
                SyntaxKind::INPUT_KW => PortDirection::Input,
                SyntaxKind::OUTPUT_KW => PortDirection::Output,
                SyntaxKind::INOUT_KW => PortDirection::Inout,
                _ => continue,
            };
            let Some(name) = port.name().map(|name| name.text()) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let width = port
                .width()
                .map(|width| clean_syntax_text(width.syntax().text().to_string()))
                .filter(|width| !width.is_empty());
            ports.push(ModulePort {
                direction,
                signed: port.is_signed(),
                name,
                width,
            });
        }
    }

    Some(ModuleSignature {
        module_name,
        params,
        ports,
    })
}

fn clean_syntax_text(raw: String) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_whitespace = false;
    let bytes = raw.as_bytes();
    let mut index = 0;
    let mut in_string = false;

    while index < bytes.len() {
        if in_string {
            let ch = raw[index..].chars().next().unwrap();
            out.push(ch);
            if ch == '\\' && index + 1 < bytes.len() {
                index += ch.len_utf8();
                let escaped = raw[index..].chars().next().unwrap();
                out.push(escaped);
                index += escaped.len_utf8();
                continue;
            }
            if ch == '"' {
                in_string = false;
            }
            index += ch.len_utf8();
            continue;
        }
        if bytes[index..].starts_with(b"//") {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            in_whitespace = true;
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            index += 2;
            while index + 1 < bytes.len() && !bytes[index..].starts_with(b"*/") {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            in_whitespace = true;
            continue;
        }
        let ch = raw[index..].chars().next().unwrap();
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
        index += ch.len_utf8();
    }
    out.trim().to_owned()
}

#[derive(Clone, Debug)]
struct VerilogToken<'a> {
    text: &'a str,
    start: usize,
    end: usize,
}

fn tokenize_verilog(source: &str) -> Vec<VerilogToken<'_>> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index].is_ascii_whitespace() {
            index += 1;
        } else if bytes[index..].starts_with(b"//") {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
        } else if bytes[index..].starts_with(b"/*") {
            index += 2;
            while index + 1 < bytes.len() && !bytes[index..].starts_with(b"*/") {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
        } else if bytes[index] == b'"' {
            let start = index;
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index = (index + 2).min(bytes.len());
                } else if bytes[index] == b'"' {
                    index += 1;
                    break;
                } else {
                    index += 1;
                }
            }
            tokens.push(VerilogToken {
                text: &source[start..index],
                start,
                end: index,
            });
        } else if is_sv_ident_start(bytes[index]) {
            let start = index;
            index += 1;
            while index < bytes.len() && is_sv_ident_continue(bytes[index]) {
                index += 1;
            }
            tokens.push(VerilogToken {
                text: &source[start..index],
                start,
                end: index,
            });
        } else if bytes[index].is_ascii_digit() {
            let start = index;
            index += 1;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric()
                    || matches!(bytes[index], b'_' | b'\'' | b'.'))
            {
                index += 1;
            }
            tokens.push(VerilogToken {
                text: &source[start..index],
                start,
                end: index,
            });
        } else {
            let start = index;
            index += 1;
            tokens.push(VerilogToken {
                text: &source[start..index],
                start,
                end: index,
            });
        }
    }
    tokens
}

fn is_sv_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$')
}

fn is_sv_ident_continue(byte: u8) -> bool {
    is_sv_ident_start(byte) || byte.is_ascii_digit()
}

fn is_sv_identifier(token: &str) -> bool {
    let mut bytes = token.bytes();
    bytes.next().is_some_and(is_sv_ident_start) && bytes.all(is_sv_ident_continue)
}

fn find_matching_delim(
    tokens: &[VerilogToken<'_>],
    open_index: usize,
    open: &str,
    close: &str,
) -> Option<usize> {
    if tokens.get(open_index)?.text != open {
        return None;
    }
    let mut depth = 0usize;
    for (idx, token) in tokens.iter().enumerate().skip(open_index) {
        if token.text == open {
            depth += 1;
        } else if token.text == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn split_top_level_commas<'a>(tokens: &'a [VerilogToken<'a>]) -> Vec<&'a [VerilogToken<'a>]> {
    let mut parts = Vec::new();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut start = 0usize;
    for (idx, token) in tokens.iter().enumerate() {
        match token.text {
            "(" => paren += 1,
            ")" => paren = paren.saturating_sub(1),
            "[" => bracket += 1,
            "]" => bracket = bracket.saturating_sub(1),
            "{" => brace += 1,
            "}" => brace = brace.saturating_sub(1),
            "," if paren == 0 && bracket == 0 && brace == 0 => {
                if start < idx {
                    parts.push(&tokens[start..idx]);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < tokens.len() {
        parts.push(&tokens[start..]);
    }
    parts
}

fn parse_verilog_signature(source: &str) -> Option<ModuleSignature> {
    let tokens = tokenize_verilog(source);
    let module_kw_idx = tokens.iter().position(|token| token.text == "module")?;
    let mut cursor = module_kw_idx + 1;
    // Skip optional lifetime keyword (`static` / `automatic`).
    if matches!(
        tokens.get(cursor).map(|token| token.text),
        Some("static" | "automatic")
    ) {
        cursor += 1;
    }
    let module_name = tokens
        .get(cursor)
        .filter(|token| is_sv_identifier(token.text))?
        .text
        .to_owned();
    cursor += 1;

    // Optional SystemVerilog package imports `import pkg::*;` before parameter/port list.
    while tokens.get(cursor).map(|token| token.text) == Some("import") {
        while let Some(token) = tokens.get(cursor) {
            cursor += 1;
            if token.text == ";" {
                break;
            }
        }
    }

    let mut params = Vec::new();
    if tokens.get(cursor).map(|token| token.text) == Some("#")
        && tokens.get(cursor + 1).map(|token| token.text) == Some("(")
    {
        let close = find_matching_delim(&tokens, cursor + 1, "(", ")")?;
        params = parse_verilog_params(source, &tokens[cursor + 2..close]);
        cursor = close + 1;
    }

    let mut ports = Vec::new();
    if tokens.get(cursor).map(|token| token.text) == Some("(") {
        let close = find_matching_delim(&tokens, cursor, "(", ")")?;
        let port_tokens = &tokens[cursor + 1..close];
        let has_ansi_direction = port_tokens
            .iter()
            .any(|token| matches!(token.text, "input" | "output" | "inout"));
        if has_ansi_direction {
            ports = parse_verilog_ansi_ports(source, port_tokens);
        } else {
            let port_names: Vec<String> = split_top_level_commas(port_tokens)
                .into_iter()
                .filter_map(|chunk| chunk.last().map(|token| token.text.to_owned()))
                .filter(|name| is_sv_identifier(name))
                .collect();
            let body_end = tokens[close + 1..]
                .iter()
                .position(|token| token.text == "endmodule")
                .map_or(tokens.len(), |offset| close + 1 + offset);
            ports = parse_verilog_non_ansi_ports(source, &tokens[close + 1..body_end], &port_names);
        }
    }

    Some(ModuleSignature {
        module_name,
        params,
        ports,
    })
}

fn parse_verilog_params(source: &str, tokens: &[VerilogToken<'_>]) -> Vec<ModuleParam> {
    let mut params = Vec::new();
    for chunk in split_top_level_commas(tokens) {
        if chunk.is_empty() {
            continue;
        }
        let eq_pos = chunk.iter().position(|token| token.text == "=");
        let lhs = match eq_pos {
            Some(pos) => &chunk[..pos],
            None => chunk,
        };
        let Some(name_token) = lhs.iter().rev().find(|token| {
            is_sv_identifier(token.text)
                && !matches!(
                    token.text,
                    "parameter"
                        | "localparam"
                        | "type"
                        | "integer"
                        | "int"
                        | "real"
                        | "string"
                        | "logic"
                        | "bit"
                        | "reg"
                        | "signed"
                        | "unsigned"
                )
        }) else {
            continue;
        };
        if lhs.iter().any(|token| token.text == "localparam") {
            continue;
        }
        let default = eq_pos.and_then(|pos| {
            let rhs = &chunk[pos + 1..];
            let first = rhs.first()?;
            let last = rhs.last()?;
            let cleaned = clean_syntax_text(source[first.start..last.end].to_owned());
            (!cleaned.is_empty()).then_some(cleaned)
        });
        params.push(ModuleParam {
            name: name_token.text.to_owned(),
            required: default.is_none(),
            default,
            constraint: None,
        });
    }
    params
}

fn parse_verilog_ansi_ports(source: &str, tokens: &[VerilogToken<'_>]) -> Vec<ModulePort> {
    let mut ports = Vec::new();
    let mut current_direction: Option<PortDirection> = None;
    let mut current_signed = false;
    let mut current_width: Option<String> = None;

    for chunk in split_top_level_commas(tokens) {
        if chunk.is_empty() {
            continue;
        }
        // Ignore any default port assignment `= expr`.
        let effective = match chunk.iter().position(|token| token.text == "=") {
            Some(pos) => &chunk[..pos],
            None => chunk,
        };
        if effective.is_empty() {
            continue;
        }

        let mut idx = 0usize;
        if let Some(direction) = parse_direction(effective[idx].text) {
            current_direction = Some(direction);
            current_signed = false;
            current_width = None;
            idx += 1;

            // Consume optional net/data type keywords, signedness, and packed dimensions.
            let mut packed_dims = Vec::new();
            while idx < effective.len() {
                let text = effective[idx].text;
                if matches!(
                    text,
                    "wire"
                        | "reg"
                        | "logic"
                        | "bit"
                        | "var"
                        | "tri"
                        | "uwire"
                        | "integer"
                        | "int"
                        | "shortint"
                        | "longint"
                        | "byte"
                        | "unsigned"
                ) {
                    idx += 1;
                } else if text == "signed" {
                    current_signed = true;
                    idx += 1;
                } else if text == "[" {
                    if let Some(close) = find_matching_delim(effective, idx, "[", "]") {
                        let start = effective[idx].start;
                        let end = effective[close].end;
                        packed_dims.push(clean_syntax_text(source[start..end].to_owned()));
                        idx = close + 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            if !packed_dims.is_empty() {
                current_width = Some(packed_dims.concat());
            }
        }

        let Some(direction) = current_direction else {
            continue;
        };

        // Remaining tokens should be `<name>` followed by optional unpacked dimensions `[...]`.
        let Some(name_token) = effective
            .get(idx)
            .filter(|token| is_sv_identifier(token.text))
        else {
            continue;
        };
        idx += 1;

        let mut dims = Vec::new();
        if let Some(width) = &current_width {
            dims.push(width.clone());
        }
        while idx < effective.len() {
            if effective[idx].text == "["
                && let Some(close) = find_matching_delim(effective, idx, "[", "]")
            {
                let start = effective[idx].start;
                let end = effective[close].end;
                dims.push(clean_syntax_text(source[start..end].to_owned()));
                idx = close + 1;
            } else {
                idx += 1;
            }
        }

        ports.push(ModulePort {
            direction,
            signed: current_signed,
            name: name_token.text.to_owned(),
            width: (!dims.is_empty()).then(|| dims.concat()),
        });
    }

    ports
}

fn parse_verilog_non_ansi_ports(
    source: &str,
    body_tokens: &[VerilogToken<'_>],
    port_order: &[String],
) -> Vec<ModulePort> {
    let mut found = Vec::new();
    let mut idx = 0usize;
    while idx < body_tokens.len() {
        if parse_direction(body_tokens[idx].text).is_some() {
            let start = idx;
            while idx < body_tokens.len() && body_tokens[idx].text != ";" {
                idx += 1;
            }
            found.extend(parse_verilog_ansi_ports(source, &body_tokens[start..idx]));
        }
        idx += 1;
    }

    if port_order.is_empty() {
        return found;
    }
    let mut ordered = Vec::new();
    for name in port_order {
        if let Some(port) = found.iter().find(|port| port.name == *name) {
            ordered.push(port.clone());
        }
    }
    ordered
}

fn parse_direction(token: &str) -> Option<PortDirection> {
    match token {
        "input" => Some(PortDirection::Input),
        "output" => Some(PortDirection::Output),
        "inout" => Some(PortDirection::Inout),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use alchitry_library::ComponentLibrary;

    use super::{
        PortDirection, generate_lucid_instantiation, parse_component_signature,
        parse_lucid_signature, parse_verilog_signature,
    };

    #[test]
    fn parses_lucid_uart_tx_signature_and_generates_instantiation() {
        let catalog = ComponentLibrary::default().catalog();
        let uart_tx = catalog
            .iter()
            .find(|entry| entry.file == "Interfaces/uart_tx.luc")
            .expect("uart_tx built-in component should exist");

        let signature = parse_component_signature(&uart_tx.file, &uart_tx.component.text)
            .expect("uart_tx should parse");
        assert_eq!(signature.module_name, "uart_tx");
        assert_eq!(signature.params.len(), 2);
        assert_eq!(signature.params[0].name, "CLK_FREQ");
        assert_eq!(signature.params[0].default.as_deref(), Some("100_000_000"));
        assert!(signature.params[0].required);
        assert_eq!(
            signature.params[0].constraint.as_deref(),
            Some("CLK_FREQ > 0")
        );
        assert_eq!(signature.params[1].name, "BAUD");
        assert_eq!(signature.params[1].default.as_deref(), Some("1_000_000"));

        assert_eq!(signature.ports.len(), 6);
        assert_eq!(signature.ports[0].name, "clk");
        assert_eq!(signature.ports[0].direction, PortDirection::Input);
        assert_eq!(signature.ports[4].name, "data");
        assert_eq!(signature.ports[4].width.as_deref(), Some("[8]"));

        let snippet = generate_lucid_instantiation(&signature);
        assert_eq!(
            snippet,
            "uart_tx my_uart_tx (#CLK_FREQ(100_000_000), #BAUD(1_000_000), .clk(clk), .rst(rst))\n// Inputs: data[8], new_data\n// Outputs: tx, busy"
        );
    }

    #[test]
    fn parses_verilog_simple_ram_and_generates_lucid_instantiation() {
        let catalog = ComponentLibrary::default().catalog();
        let simple_ram = catalog
            .iter()
            .find(|entry| entry.file == "Memory/simple_ram.v")
            .expect("simple_ram built-in component should exist");

        let signature = parse_component_signature(&simple_ram.file, &simple_ram.component.text)
            .expect("simple_ram should parse");
        assert_eq!(signature.module_name, "simple_ram");
        assert_eq!(signature.params.len(), 2);
        assert_eq!(signature.params[0].name, "WIDTH");
        assert_eq!(signature.params[0].default.as_deref(), Some("1"));
        assert_eq!(signature.params[1].name, "ENTRIES");
        assert_eq!(signature.params[1].default.as_deref(), Some("1"));

        let port_names: Vec<&str> = signature.ports.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            port_names,
            vec!["clk", "address", "read_data", "write_data", "write_enable"]
        );
        assert_eq!(
            signature.ports[1].width.as_deref(),
            Some("[$clog2(ENTRIES)-1:0]")
        );
        assert_eq!(signature.ports[2].direction, PortDirection::Output);
        assert_eq!(signature.ports[2].width.as_deref(), Some("[WIDTH-1:0]"));

        let snippet = generate_lucid_instantiation(&signature);
        assert!(snippet.contains("simple_ram my_simple_ram (#WIDTH(1), #ENTRIES(1), .clk(clk))"));
        assert!(snippet.contains(
            "// Inputs: address[$clog2(ENTRIES)-1:0], write_data[WIDTH-1:0], write_enable"
        ));
        assert!(snippet.contains("// Outputs: read_data[WIDTH-1:0]"));
    }

    #[test]
    fn parses_systemverilog_typed_signed_and_non_ansi_modules() {
        let sv_source = r#"
            module dsp_mac #(
                parameter int WIDTH = 16,
                parameter logic [3:0] SCALE = 4'd2
            )(
                input logic clk, rst,
                input logic signed [WIDTH-1:0] a, b,
                inout wire [7:0] bus,
                output logic signed [WIDTH*2-1:0] acc
            );
            endmodule
        "#;
        let signature = parse_verilog_signature(sv_source).expect("SV module should parse");
        assert_eq!(signature.module_name, "dsp_mac");
        assert_eq!(signature.params.len(), 2);
        assert_eq!(signature.params[0].name, "WIDTH");
        assert_eq!(signature.params[0].default.as_deref(), Some("16"));
        assert_eq!(signature.params[1].name, "SCALE");
        assert_eq!(signature.params[1].default.as_deref(), Some("4'd2"));
        assert_eq!(signature.ports.len(), 6);
        assert_eq!(signature.ports[1].name, "rst");
        assert_eq!(signature.ports[1].direction, PortDirection::Input);
        assert!(signature.ports[2].signed);
        assert_eq!(signature.ports[2].width.as_deref(), Some("[WIDTH-1:0]"));
        assert!(signature.ports[3].signed);
        assert_eq!(signature.ports[3].name, "b");
        assert_eq!(signature.ports[4].direction, PortDirection::Inout);
        assert_eq!(signature.ports[5].direction, PortDirection::Output);

        let snippet = generate_lucid_instantiation(&signature);
        assert!(snippet.contains(".clk(clk)"));
        assert!(snippet.contains(".rst(rst)"));
        assert!(snippet.contains(".bus(bus)"));

        let non_ansi = r#"
            module legacy_buf (clk, din, dout);
                input clk;
                input [7:0] din;
                output reg [7:0] dout;
            endmodule
        "#;
        let legacy = parse_verilog_signature(non_ansi).expect("non-ANSI module should parse");
        assert_eq!(legacy.module_name, "legacy_buf");
        assert_eq!(legacy.ports.len(), 3);
        assert_eq!(legacy.ports[1].name, "din");
        assert_eq!(legacy.ports[1].width.as_deref(), Some("[7:0]"));
        assert_eq!(legacy.ports[2].direction, PortDirection::Output);
    }

    #[test]
    fn parses_lucid_global_only_file_as_none() {
        let global_only = "global Dvi {\n    const CTRLTOKEN0 = 10b1101010100\n}\n";
        assert!(parse_lucid_signature(global_only).is_none());
    }

    #[test]
    fn all_builtin_library_components_parse_and_generate_valid_lucid_snippets() {
        let catalog = ComponentLibrary::default().catalog();
        assert!(!catalog.is_empty());

        let mut parsed_modules = 0usize;
        for entry in &catalog {
            let sig = parse_component_signature(&entry.file, &entry.component.text);
            if entry.file.ends_with(".acf") {
                assert!(
                    sig.is_none(),
                    "constraint file {} should not have a module signature",
                    entry.file
                );
                continue;
            }
            if entry.file.ends_with(".v") {
                let sig = sig.unwrap_or_else(|| {
                    panic!("Verilog component {} failed to parse signature", entry.file)
                });
                assert!(!sig.module_name.is_empty());
                assert!(
                    !sig.ports.is_empty(),
                    "Verilog component {} should have ports",
                    entry.file
                );
                parsed_modules += 1;
                let snippet = generate_lucid_instantiation(&sig);
                let wrapper = format!("module check () {{\n{snippet}\n}}\n");
                let parsed = lucid_syntax::parse(&wrapper);
                assert!(
                    parsed.errors().is_empty(),
                    "generated Lucid snippet for {} had syntax errors {:?}:\n{snippet}",
                    entry.file,
                    parsed.errors()
                );
            } else if entry.file.ends_with(".luc") {
                let has_module = lucid_syntax::parse(&entry.component.text)
                    .tree()
                    .items()
                    .any(|item| matches!(item, lucid_syntax::ast::Item::Module(_)));
                if has_module {
                    let sig = sig.unwrap_or_else(|| {
                        panic!("Lucid component {} failed to parse signature", entry.file)
                    });
                    assert!(!sig.module_name.is_empty());
                    assert!(
                        !sig.ports.is_empty(),
                        "Lucid component {} should have ports",
                        entry.file
                    );
                    parsed_modules += 1;
                    let snippet = generate_lucid_instantiation(&sig);
                    let wrapper = format!("module check () {{\n{snippet}\n}}\n");
                    let parsed = lucid_syntax::parse(&wrapper);
                    assert!(
                        parsed.errors().is_empty(),
                        "generated Lucid snippet for {} had syntax errors {:?}:\n{snippet}",
                        entry.file,
                        parsed.errors()
                    );
                } else {
                    assert!(sig.is_none());
                }
            }
        }
        assert!(
            parsed_modules >= 45,
            "expected at least 45 parsed built-in modules, got {parsed_modules}"
        );
    }
}
