/// Kind of Tcl object selector used by a parsed `create_clock` target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NativeClockTargetKind {
    #[default]
    Port,
    Pin,
    Net,
}

/// Primary clock constraint parsed from a native `.xdc` or `.sdc` file
/// (`create_clock -period <ns> [-name <name>] [get_ports <port>]`).
#[derive(Clone, Debug, PartialEq)]
pub struct NativeClockConstraint {
    pub port: String,
    pub target_kind: NativeClockTargetKind,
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
    let mut open_braces = 0usize;
    let mut open_brackets = 0usize;
    let mut in_double = false;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if logical_line.is_empty() && (trimmed.is_empty() || trimmed.starts_with('#')) {
            continue;
        }
        let line_no_comment = if open_braces == 0 && open_brackets == 0 && !in_double {
            strip_inline_comment(raw_line)
        } else {
            raw_line
        };
        let trimmed_end = line_no_comment.trim_end();
        let has_line_continuation = if open_braces == 0 {
            has_unescaped_trailing_backslash(trimmed_end)
        } else {
            false
        };
        let piece = if has_line_continuation {
            &trimmed_end[..trimmed_end.len() - 1]
        } else {
            trimmed_end
        };
        update_tcl_nesting(piece, &mut open_braces, &mut open_brackets, &mut in_double);
        logical_line.push_str(piece);
        if has_line_continuation || open_braces > 0 || open_brackets > 0 || in_double {
            logical_line.push(' ');
            continue;
        }
        for statement in split_tcl_statements(&logical_line) {
            constraints.extend(parse_create_clock_statement(statement));
        }
        logical_line.clear();
    }

    if !logical_line.is_empty() {
        for statement in split_tcl_statements(&logical_line) {
            constraints.extend(parse_create_clock_statement(statement));
        }
    }

    constraints
}

fn has_unescaped_trailing_backslash(line: &str) -> bool {
    let trailing = line.bytes().rev().take_while(|&b| b == b'\\').count();
    trailing % 2 == 1
}

fn update_tcl_nesting(
    piece: &str,
    brace_depth: &mut usize,
    bracket_depth: &mut usize,
    in_double: &mut bool,
) {
    let mut escaped = false;
    for &b in piece.as_bytes() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'"' if *brace_depth == 0 => *in_double = !*in_double,
            b'{' if !*in_double => *brace_depth += 1,
            b'}' if !*in_double => *brace_depth = brace_depth.saturating_sub(1),
            b'[' if !*in_double && *brace_depth == 0 => *bracket_depth += 1,
            b']' if !*in_double && *brace_depth == 0 => {
                *bracket_depth = bracket_depth.saturating_sub(1);
            }
            _ => {}
        }
    }
}

fn strip_inline_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_double = false;
    let mut brace_depth = 0usize;
    let mut escaped = false;

    for (idx, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'"' if brace_depth == 0 => in_double = !in_double,
            b'{' if !in_double => brace_depth += 1,
            b'}' if !in_double => brace_depth = brace_depth.saturating_sub(1),
            b'#' if !in_double && brace_depth == 0 => {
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
            b'"' if brace_depth == 0 => in_double = !in_double,
            b'{' if !in_double => brace_depth += 1,
            b'}' if !in_double => brace_depth = brace_depth.saturating_sub(1),
            b'[' if !in_double && brace_depth == 0 => bracket_depth += 1,
            b']' if !in_double && brace_depth == 0 => {
                bracket_depth = bracket_depth.saturating_sub(1);
            }
            b';' if !in_double && brace_depth == 0 && bracket_depth == 0 => {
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

fn parse_create_clock_statement(statement: &str) -> Vec<NativeClockConstraint> {
    let trimmed = statement.trim();
    let Some(rest) = trimmed.strip_prefix("create_clock") else {
        return Vec::new();
    };
    if !rest.chars().next().is_some_and(char::is_whitespace) {
        return Vec::new();
    }

    let tokens = tokenize_tcl_args(rest);
    let mut period_ns: Option<f64> = None;
    let mut clock_name: Option<String> = None;
    let mut targets: Option<(NativeClockTargetKind, Vec<String>)> = None;

    let mut i = 0usize;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-period" => {
                if let Some(val) = tokens.get(i + 1) {
                    let Ok(parsed) = unwrap_tcl_token(val).parse::<f64>() else {
                        return Vec::new();
                    };
                    if !parsed.is_finite() || parsed <= 0.0 {
                        return Vec::new();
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
                        clock_name = Some(name);
                    }
                    i += 2;
                    continue;
                }
            }
            "-waveform" => {
                i += 2;
                continue;
            }
            token if token.starts_with('[') && token.ends_with(']') && targets.is_none() => {
                targets = extract_targets_from_bracket_cmd(token);
            }
            _ => {}
        }
        i += 1;
    }

    let Some(period_ns) = period_ns else {
        return Vec::new();
    };
    let Some((target_kind, target_names)) = targets else {
        return Vec::new();
    };
    let frequency_hz = (1_000_000_000.0 / period_ns).round();
    if !frequency_hz.is_finite() || frequency_hz < 1.0 || frequency_hz > (u64::MAX as f64) {
        return Vec::new();
    }
    let frequency_hz = frequency_hz as u64;

    target_names
        .into_iter()
        .map(|port| NativeClockConstraint {
            port,
            target_kind,
            clock_name: clock_name.clone(),
            period_ns,
            frequency_hz,
        })
        .collect()
}

fn extract_targets_from_bracket_cmd(
    bracketed: &str,
) -> Option<(NativeClockTargetKind, Vec<String>)> {
    let inner = bracketed.strip_prefix('[')?.strip_suffix(']')?.trim();
    let tokens = tokenize_tcl_args(inner);
    let target_kind = match tokens.first()?.as_str() {
        "get_ports" => NativeClockTargetKind::Port,
        "get_pins" => NativeClockTargetKind::Pin,
        "get_nets" => NativeClockTargetKind::Net,
        _ => return None,
    };
    // Skip flags like `-quiet` or `-of_objects <arg>` and collect positional target items.
    let mut i = 1usize;
    let mut targets = Vec::new();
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
        targets.extend(expand_tcl_target_token(tok));
        i += 1;
    }
    (!targets.is_empty()).then_some((target_kind, targets))
}

fn expand_tcl_target_token(token: &str) -> Vec<String> {
    let trimmed = token.trim().trim_end_matches(';');
    if let Some(inner) = trimmed.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        let inner = inner.trim();
        if inner.is_empty() {
            return Vec::new();
        }
        return tokenize_tcl_args(inner)
            .into_iter()
            .map(|item| unwrap_tcl_token(&item))
            .filter(|item| !item.is_empty())
            .collect();
    }
    let cleaned = unwrap_tcl_token(trimmed);
    if cleaned.is_empty() {
        Vec::new()
    } else {
        vec![cleaned]
    }
}

fn unwrap_tcl_token(token: &str) -> String {
    let trimmed = token.trim().trim_end_matches(';');
    if let Some(inner) = trimmed.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        // Inside braces, Tcl passes text literally (no backslash substitution except `\{`/`\}`).
        return unescape_tcl_braced(inner.trim());
    }
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(str::trim)
        .unwrap_or(trimmed);
    unescape_tcl_word(unquoted)
}

fn unescape_tcl_braced(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next) = chars.peek()
            && matches!(next, '{' | '}' | '[' | ']')
        {
            out.push(next);
            chars.next();
            continue;
        }
        out.push(ch);
    }
    out
}

fn unescape_tcl_word(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(next) = chars.next()
        {
            out.push(next);
            continue;
        }
        out.push(ch);
    }
    out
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
            b'"' => {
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
                    if bytes[i] == b'"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                tokens.push(input[start..i].to_owned());
            }
            _ => {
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
                    if bytes[i].is_ascii_whitespace() {
                        break;
                    }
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
    use super::{NativeClockConstraint, NativeClockTargetKind, parse_native_clock_constraints};

    #[test]
    fn parses_vivado_xdc_and_synplify_sdc_create_clock_constraints() {
        let xdc = "\
# create_clock -period 10 [get_ports commented]
create_clock -name sys_clk -period 10.000 [get_ports {clk}]
create_clock -period 20 -waveform {0 10} [get_ports \"data_clk\"]
create_clock -period 8.0 \\
    -name {fast_clk} \\
    [get_ports fast_in]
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
                    target_kind: NativeClockTargetKind::Port,
                    clock_name: Some("sys_clk".to_owned()),
                    period_ns: 10.0,
                    frequency_hz: 100_000_000,
                },
                NativeClockConstraint {
                    port: "data_clk".to_owned(),
                    target_kind: NativeClockTargetKind::Port,
                    clock_name: None,
                    period_ns: 20.0,
                    frequency_hz: 50_000_000,
                },
                NativeClockConstraint {
                    port: "fast_in".to_owned(),
                    target_kind: NativeClockTargetKind::Port,
                    clock_name: Some("fast_clk".to_owned()),
                    period_ns: 8.0,
                    frequency_hz: 125_000_000,
                },
                NativeClockConstraint {
                    port: "clk_bus[0]".to_owned(),
                    target_kind: NativeClockTargetKind::Port,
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

    #[test]
    fn splits_multi_port_lists_tracks_target_kind_and_handles_tcl_escapes_and_multiline_braces() {
        let xdc = "\
# Don't let apostrophes break Tcl parsing
create_clock -period 10.0 -waveform {
    0
    5
} [get_ports {
    clk_a
    clk_b
}]
create_clock -period 20.0 [get_ports clk_bus\\[1\\]]
create_clock -period 5.0 [get_pins u_pll/clk_out]; # user's PLL output
create_clock -period 8.0 [get_nets clk_net]
";
        let clocks = parse_native_clock_constraints(xdc);
        assert_eq!(
            clocks,
            vec![
                NativeClockConstraint {
                    port: "clk_a".to_owned(),
                    target_kind: NativeClockTargetKind::Port,
                    clock_name: None,
                    period_ns: 10.0,
                    frequency_hz: 100_000_000,
                },
                NativeClockConstraint {
                    port: "clk_b".to_owned(),
                    target_kind: NativeClockTargetKind::Port,
                    clock_name: None,
                    period_ns: 10.0,
                    frequency_hz: 100_000_000,
                },
                NativeClockConstraint {
                    port: "clk_bus[1]".to_owned(),
                    target_kind: NativeClockTargetKind::Port,
                    clock_name: None,
                    period_ns: 20.0,
                    frequency_hz: 50_000_000,
                },
                NativeClockConstraint {
                    port: "u_pll/clk_out".to_owned(),
                    target_kind: NativeClockTargetKind::Pin,
                    clock_name: None,
                    period_ns: 5.0,
                    frequency_hz: 200_000_000,
                },
                NativeClockConstraint {
                    port: "clk_net".to_owned(),
                    target_kind: NativeClockTargetKind::Net,
                    clock_name: None,
                    period_ns: 8.0,
                    frequency_hz: 125_000_000,
                },
            ]
        );
    }
}
