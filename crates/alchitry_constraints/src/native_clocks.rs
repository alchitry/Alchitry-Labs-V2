/// Primary clock constraint parsed from a native `.xdc` or `.sdc` file
/// (`create_clock -period <ns> [-name <name>] [get_ports <port>]`).
#[derive(Clone, Debug, PartialEq)]
pub struct NativeClockConstraint {
    pub port: String,
    pub clock_name: Option<String>,
    pub period_ns: f64,
    pub frequency_hz: u64,
}

/// Extracts `create_clock -period <ns>` constraints from native `.xdc` or `.sdc`
/// constraint text.
///
/// Ignores comments (`# ...`), `create_generated_clock`, non-positive / non-finite
/// periods, and entries without a valid target port/pin/net.
pub fn parse_native_clock_constraints(text: &str) -> Vec<NativeClockConstraint> {
    let mut constraints = Vec::new();
    let mut logical_line = String::new();

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if logical_line.is_empty() && (trimmed.is_empty() || trimmed.starts_with('#')) {
            continue;
        }
        let line_no_comment = strip_inline_comment(raw_line);
        let trimmed_end = line_no_comment.trim_end();
        if let Some(continued) = trimmed_end.strip_suffix('\\') {
            logical_line.push_str(continued);
            logical_line.push(' ');
            continue;
        }
        logical_line.push_str(trimmed_end);
        for statement in split_tcl_statements(&logical_line) {
            if let Some(clock) = parse_create_clock_statement(statement) {
                constraints.push(clock);
            }
        }
        logical_line.clear();
    }

    if !logical_line.is_empty() {
        for statement in split_tcl_statements(&logical_line) {
            if let Some(clock) = parse_create_clock_statement(statement) {
                constraints.push(clock);
            }
        }
    }

    constraints
}

fn strip_inline_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_double = false;
    let mut in_single = false;
    let mut brace_depth = 0usize;
    let mut escaped = false;

    for (idx, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'"' if !in_single && brace_depth == 0 => in_double = !in_double,
            b'\'' if !in_double && brace_depth == 0 => in_single = !in_single,
            b'{' if !in_double && !in_single => brace_depth += 1,
            b'}' if !in_double && !in_single => brace_depth = brace_depth.saturating_sub(1),
            b'#' if !in_double && !in_single && brace_depth == 0 => {
                // In Tcl, `#` starts a comment at the beginning of a command (or after `;`).
                let before = line[..idx].trim_end();
                if before.is_empty() || before.ends_with(';') {
                    return &line[..idx];
                }
            }
            _ => {}
        }
    }
    line
}

fn split_tcl_statements(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_double = false;
    let mut in_single = false;
    let mut brace_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut escaped = false;

    for (idx, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'"' if !in_single && brace_depth == 0 => in_double = !in_double,
            b'\'' if !in_double && brace_depth == 0 => in_single = !in_single,
            b'{' if !in_double && !in_single => brace_depth += 1,
            b'}' if !in_double && !in_single => brace_depth = brace_depth.saturating_sub(1),
            b'[' if !in_double && !in_single && brace_depth == 0 => bracket_depth += 1,
            b']' if !in_double && !in_single && brace_depth == 0 => {
                bracket_depth = bracket_depth.saturating_sub(1);
            }
            b';' if !in_double && !in_single && brace_depth == 0 && bracket_depth == 0 => {
                let slice = line[start..idx].trim();
                if !slice.is_empty() {
                    out.push(slice);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn parse_create_clock_statement(statement: &str) -> Option<NativeClockConstraint> {
    let trimmed = statement.trim();
    let rest = trimmed.strip_prefix("create_clock")?;
    if !rest.chars().next().is_some_and(char::is_whitespace) {
        return None;
    }

    let tokens = tokenize_tcl_args(rest);
    let mut period_ns: Option<f64> = None;
    let mut clock_name: Option<String> = None;
    let mut target_port: Option<String> = None;

    let mut i = 0usize;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-period" => {
                if let Some(val) = tokens.get(i + 1) {
                    let parsed = unwrap_tcl_token(val).parse::<f64>().ok()?;
                    if !parsed.is_finite() || parsed <= 0.0 {
                        return None;
                    }
                    period_ns = Some(parsed);
                    i += 2;
                    continue;
                }
            }
            "-name" => {
                if let Some(val) = tokens.get(i + 1) {
                    let name = unwrap_tcl_token(val);
                    if !name.is_empty() {
                        clock_name = Some(name.to_owned());
                    }
                    i += 2;
                    continue;
                }
            }
            "-waveform" => {
                i += 2;
                continue;
            }
            token if token.starts_with('[') && token.ends_with(']') && target_port.is_none() => {
                target_port = extract_target_from_bracket_cmd(token);
            }
            _ => {}
        }
        i += 1;
    }

    let period_ns = period_ns?;
    let port = target_port?;
    let frequency_hz = (1_000_000_000.0 / period_ns).round();
    if !frequency_hz.is_finite() || frequency_hz < 1.0 || frequency_hz > (u64::MAX as f64) {
        return None;
    }
    Some(NativeClockConstraint {
        port,
        clock_name,
        period_ns,
        frequency_hz: frequency_hz as u64,
    })
}

fn extract_target_from_bracket_cmd(bracketed: &str) -> Option<String> {
    let inner = bracketed.strip_prefix('[')?.strip_suffix(']')?.trim();
    let tokens = tokenize_tcl_args(inner);
    let cmd = tokens.first()?.as_str();
    if !matches!(cmd, "get_ports" | "get_pins" | "get_nets") {
        return None;
    }
    // Skip flags like `-quiet` or `-of_objects <arg>` and pick the last positional target token.
    let mut i = 1usize;
    let mut target = None;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok.starts_with('-') {
            if matches!(tok, "-filter" | "-of_objects") {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        let cleaned = unwrap_tcl_token(tok);
        if !cleaned.is_empty() {
            target = Some(cleaned.to_owned());
        }
        i += 1;
    }
    target
}

fn unwrap_tcl_token(token: &str) -> &str {
    let trimmed = token.trim().trim_end_matches(';');
    if let Some(inner) = trimmed.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        inner.trim()
    } else if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        inner.trim()
    } else if let Some(inner) = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
    {
        inner.trim()
    } else {
        trimmed
    }
}

fn tokenize_tcl_args(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        match bytes[i] {
            b'{' => {
                let mut depth = 0usize;
                let mut escaped = false;
                while i < bytes.len() {
                    if escaped {
                        escaped = false;
                        i += 1;
                        continue;
                    }
                    match bytes[i] {
                        b'\\' => escaped = true,
                        b'{' => depth += 1,
                        b'}' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                tokens.push(input[start..i].to_owned());
            }
            b'[' => {
                let mut depth = 0usize;
                let mut in_double = false;
                let mut brace_depth = 0usize;
                let mut escaped = false;
                while i < bytes.len() {
                    if escaped {
                        escaped = false;
                        i += 1;
                        continue;
                    }
                    match bytes[i] {
                        b'\\' => escaped = true,
                        b'"' if brace_depth == 0 => in_double = !in_double,
                        b'{' if !in_double => brace_depth += 1,
                        b'}' if !in_double => brace_depth = brace_depth.saturating_sub(1),
                        b'[' if !in_double && brace_depth == 0 => depth += 1,
                        b']' if !in_double && brace_depth == 0 => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                tokens.push(input[start..i].to_owned());
            }
            b'"' | b'\'' => {
                let quote = bytes[i];
                i += 1;
                let mut escaped = false;
                while i < bytes.len() {
                    if escaped {
                        escaped = false;
                        i += 1;
                        continue;
                    }
                    if bytes[i] == b'\\' {
                        escaped = true;
                        i += 1;
                        continue;
                    }
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                tokens.push(input[start..i].to_owned());
            }
            _ => {
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                tokens.push(input[start..i].to_owned());
            }
        }
    }

    tokens
}

#[cfg(test)]
mod tests {
    use super::{NativeClockConstraint, parse_native_clock_constraints};

    #[test]
    fn parses_vivado_xdc_and_synplify_sdc_create_clock_constraints() {
        let xdc = "\
# create_clock -period 10 [get_ports commented]
create_clock -name sys_clk -period 10.000 [get_ports {clk}]
create_clock -period 20 -waveform {0 10} [get_ports \"data_clk\"]
create_clock -period 8.0 \\
    -name {fast_clk} \\
    [get_ports 'fast_in']
create_clock -period 25 [get_ports {clk_bus[0]}]
create_generated_clock -name div2 -source [get_ports clk] -divide_by 2 [get_pins u_div/Q]
create_clock -period 0 [get_ports zero]
create_clock -period -5 [get_ports neg]
create_clock -period NaN [get_ports nan_clk]
create_clock -period inf [get_ports inf_clk]
create_clock -period 10 [get_ports {}]
create_clock -period 10 [get_ports unclosed
";
        let clocks = parse_native_clock_constraints(xdc);
        assert_eq!(
            clocks,
            vec![
                NativeClockConstraint {
                    port: "clk".to_owned(),
                    clock_name: Some("sys_clk".to_owned()),
                    period_ns: 10.0,
                    frequency_hz: 100_000_000,
                },
                NativeClockConstraint {
                    port: "data_clk".to_owned(),
                    clock_name: None,
                    period_ns: 20.0,
                    frequency_hz: 50_000_000,
                },
                NativeClockConstraint {
                    port: "fast_in".to_owned(),
                    clock_name: Some("fast_clk".to_owned()),
                    period_ns: 8.0,
                    frequency_hz: 125_000_000,
                },
                NativeClockConstraint {
                    port: "clk_bus[0]".to_owned(),
                    clock_name: None,
                    period_ns: 25.0,
                    frequency_hz: 40_000_000,
                },
            ]
        );
    }

    #[test]
    fn handles_semicolon_separated_and_inline_comment_statements() {
        let sdc = "create_clock -period 5.0 [get_ports {clk}]; # 200 MHz\n\
                   create_clock -period 12.5 [get_ports aux]; create_clock -period 40 [get_ports -regexp slow]\n";
        let clocks = parse_native_clock_constraints(sdc);
        assert_eq!(clocks.len(), 3);
        assert_eq!(clocks[0].port, "clk");
        assert_eq!(clocks[0].frequency_hz, 200_000_000);
        assert_eq!(clocks[1].port, "aux");
        assert_eq!(clocks[1].frequency_hz, 80_000_000);
        assert_eq!(clocks[2].port, "slow");
        assert_eq!(clocks[2].frequency_hz, 25_000_000);
    }
}
