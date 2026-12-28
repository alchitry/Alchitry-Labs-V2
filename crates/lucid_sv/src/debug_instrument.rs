//! Post-translation SystemVerilog signal-bubbling & hardware debugger
//! auto-instrumentation pass.
//!
//! Given a translated [`Translation`] (SV files + [`NameMap`]) and a list of
//! tapped Lucid signal paths (either top-level or nested inside child module
//! instances), this pass:
//! 1. Resolves every Lucid path to its exact translated SystemVerilog identifier.
//! 2. Bubbles nested child signals up through module port lists via synthetic
//!    `output logic [N-1:0] __alchitry_dbg_tap` ports so synthesis works
//!    identically across Vivado (Artix-7) and iCEcube2/IceStorm (iCE40).
//! 3. Instantiates the selected `dbg_core_*` profile and transport adapter
//!    inside the top module wired to the flattened probe bus.

use std::collections::BTreeMap;

use crate::{NameMap, Translation};

/// Core profile to instantiate during auto-instrumentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstrumentProfile {
    Simple,
    Balanced,
    Full,
}

/// Transport adapter to instantiate alongside the core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstrumentTransport {
    Jtag { chain: u8 },
    Uart { clk_freq_hz: u64, baud: u32 },
    Spi,
    Ft,
}

/// One tapped signal to wire into the probe bus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TappedSignal {
    /// Hierarchical Lucid path relative to the top module (e.g. `"ctr.q"` or `"sub.rx_data"`).
    pub lucid_path: String,
    /// Bit width of this signal.
    pub width: u32,
}

/// Full specification for instrumenting a translated Lucid design.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DebugInstrumentSpec {
    pub top_module: String,
    pub clock_lucid: String,
    pub reset_lucid: Option<String>,
    pub profile: InstrumentProfile,
    pub transport: InstrumentTransport,
    pub capture_width: Option<u32>,
    pub ram_width: u32,
    pub ram_depth: u32,
    pub page_words: u32,
    pub schema_hash: u64,
    pub signals: Vec<TappedSignal>,
}

/// Result of instrumenting a [`Translation`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstrumentedResult {
    pub probe_width: u32,
    pub capture_width: u32,
    pub required_components: Vec<&'static str>,
}

/// Checks whether `ident` appears as a standalone Verilog identifier in `sv_text`.
fn has_sv_ident(sv_text: &str, ident: &str) -> bool {
    if ident.is_empty() {
        return false;
    }
    let is_ident_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let bytes = sv_text.as_bytes();
    let mut start = 0;
    while let Some(rel) = sv_text[start..].find(ident) {
        let pos = start + rel;
        let end = pos + ident.len();
        let before_ok = pos == 0 || !is_ident_byte(bytes[pos - 1]);
        let after_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

/// Resolves a Lucid signal expression (such as `"ctr.q"`, `"ctr.q[3:0]"`, `"state"`,
/// `"led"`, or `"pkt.header"`) within a specific module using `NameMap` and optional SV text.
pub fn resolve_sv_signal_in_module_with_sv(
    name_map: &NameMap,
    sv_module: &str,
    sv_text: Option<&str>,
    lucid_sig: &str,
) -> String {
    let (base, suffix) = match lucid_sig.find('[') {
        Some(idx) => (&lucid_sig[..idx], &lucid_sig[idx..]),
        None => (lucid_sig, ""),
    };

    if let Some(m) = name_map.modules.iter().find(|m| m.sv_module == sv_module) {
        if let Some(s) = m.signals.iter().find(|s| s.lucid_name == base) {
            return format!("{}{suffix}", s.sv_name);
        }
        let with_q = format!("{base}.q");
        if let Some(s) = m.signals.iter().find(|s| s.lucid_name == with_q) {
            return format!("{}{suffix}", s.sv_name);
        }
        if let Some((dff, member)) = base.split_once(".q.") {
            let dff_q = format!("{dff}.q");
            if let Some(s) = m.signals.iter().find(|s| s.lucid_name == dff_q) {
                return format!("{}.{member}{suffix}", s.sv_name);
            }
        }
        if let Some((dff, member)) = base.split_once(".d.") {
            let dff_d = format!("{dff}.d");
            if let Some(s) = m.signals.iter().find(|s| s.lucid_name == dff_d) {
                return format!("{}.{member}{suffix}", s.sv_name);
            }
        }
        if let Some((lhs, rhs)) = base.split_once('.')
            && rhs != "q"
            && rhs != "d"
        {
            if let Some(s) = m.signals.iter().find(|s| s.lucid_name == lhs) {
                return format!("{}.{rhs}{suffix}", s.sv_name);
            }
            let lhs_q = format!("{lhs}.q");
            if let Some(s) = m.signals.iter().find(|s| s.lucid_name == lhs_q) {
                return format!("{}.{rhs}{suffix}", s.sv_name);
            }
        }
    }

    // Fallback to standard Lucid-to-SV naming conventions
    if let Some((dff, member)) = base.split_once(".q.") {
        return format!("D_{}_q.{member}{suffix}", crate::sv_signal_name(dff));
    }
    if let Some((dff, member)) = base.split_once(".d.") {
        return format!("D_{}_d.{member}{suffix}", crate::sv_signal_name(dff));
    }
    if let Some((dff, field)) = base.split_once('.') {
        if field == "q" {
            return format!("D_{}_q{suffix}", crate::sv_signal_name(dff));
        }
        if field == "d" {
            return format!("D_{}_d{suffix}", crate::sv_signal_name(dff));
        }
        return format!("{}.{field}{suffix}", crate::sv_signal_name(dff));
    }

    let sv_base = crate::sv_signal_name(base);
    if let Some(text) = sv_text {
        let dff_q = format!("D_{sv_base}_q");
        if !has_sv_ident(text, &sv_base) && has_sv_ident(text, &dff_q) {
            return format!("{dff_q}{suffix}");
        }
    }
    format!("{sv_base}{suffix}")
}

fn is_valid_sv_mod_ident(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    if matches!(
        token,
        "module"
            | "endmodule"
            | "function"
            | "task"
            | "if"
            | "else"
            | "for"
            | "while"
            | "case"
            | "casex"
            | "casez"
            | "assign"
            | "always"
            | "always_comb"
            | "always_ff"
            | "initial"
            | "return"
            | "begin"
            | "end"
    ) {
        return false;
    }
    let bytes = token.as_bytes();
    (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'$')
}

/// Finds the matching `)` for an opening `(` at `open_pos`.
fn find_matching_paren(sv: &str, open_pos: usize) -> Option<usize> {
    let bytes = sv.as_bytes();
    if bytes.get(open_pos).copied() != Some(b'(') {
        return None;
    }
    let mut depth = 0usize;
    for (offset, &b) in bytes[open_pos..].iter().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open_pos + offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// Locates the `(open_paren, close_paren)` byte offsets of a module's header port list.
fn find_module_port_list_parens(sv: &str) -> Option<(usize, usize)> {
    let mod_pos = sv
        .lines()
        .scan(0usize, |offset, line| {
            let cur = *offset;
            *offset += line.len() + 1;
            Some((cur, line))
        })
        .find_map(|(offset, line)| {
            let trimmed_start = line.trim_start();
            if trimmed_start.starts_with("module ") {
                let ws_len = line.len() - trimmed_start.len();
                Some(offset + ws_len)
            } else {
                None
            }
        })?;

    let bytes = sv.as_bytes();
    let mut pos = mod_pos + "module ".len();
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    // Skip module name
    while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
        pos += 1;
    }
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    // Skip optional `#( ... )` parameter list
    if pos + 1 < bytes.len() && bytes[pos] == b'#' {
        pos += 1;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if bytes.get(pos).copied() == Some(b'(') {
            pos = find_matching_paren(sv, pos)? + 1;
        }
    }
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if bytes.get(pos).copied() != Some(b'(') {
        return None;
    }
    let close = find_matching_paren(sv, pos)?;
    Some((pos, close))
}

#[derive(Clone, Debug)]
struct ChildInstLocation {
    child_mod: String,
    sv_inst_name: String,
    open_paren: usize,
    close_paren: usize,
}

/// Finds a child module instantiation `inst_name` inside `parent_sv`, supporting
/// non-parameterized, single-line `#(...)`, multi-line `#(...)`, and empty `()` port lists.
fn find_child_instance(parent_sv: &str, inst_name: &str) -> Option<ChildInstLocation> {
    let escaped = crate::sv_signal_name(inst_name);
    let mut candidates = vec![inst_name];
    if escaped != inst_name {
        candidates.push(escaped.as_str());
    }

    let mut line_offsets = Vec::new();
    let mut cur = 0usize;
    let lines: Vec<&str> = parent_sv.split('\n').collect();
    for line in &lines {
        line_offsets.push(cur);
        cur += line.len() + 1;
    }

    for cand in candidates {
        for (idx, raw_line) in lines.iter().enumerate() {
            let line_no_comment = raw_line.split("//").next().unwrap_or(raw_line);
            let trimmed = line_no_comment.trim();
            if trimmed.is_empty() || trimmed.starts_with("module ") {
                continue;
            }
            for pat in [format!(" {cand} ("), format!(" {cand}(")] {
                let Some(rel_pat) = line_no_comment.find(&pat) else {
                    continue;
                };
                let before = line_no_comment[..rel_pat].trim();
                let mod_name_opt = if before == ")" {
                    // Multi-line `#(\n ... \n) inst (`
                    lines[..idx].iter().rev().find_map(|prev| {
                        let prev_nc = prev.split("//").next().unwrap_or(prev).trim();
                        if let Some((mod_part, _)) = prev_nc.split_once("#(") {
                            let tok = mod_part.split_whitespace().last().unwrap_or("");
                            is_valid_sv_mod_ident(tok).then(|| tok.to_owned())
                        } else {
                            None
                        }
                    })
                } else if let Some((mod_part, _)) = before.split_once("#(") {
                    // Single-line `child_mod #(.W(4)) inst (`
                    let tok = mod_part.trim();
                    is_valid_sv_mod_ident(tok).then(|| tok.to_owned())
                } else {
                    // Direct `child_mod inst (`
                    is_valid_sv_mod_ident(before).then(|| before.to_owned())
                };

                if let Some(child_mod) = mod_name_opt {
                    let open_paren = line_offsets[idx] + rel_pat + pat.len() - 1;
                    if let Some(close_paren) = find_matching_paren(parent_sv, open_paren) {
                        return Some(ChildInstLocation {
                            child_mod,
                            sv_inst_name: cand.to_owned(),
                            open_paren,
                            close_paren,
                        });
                    }
                }
            }
        }
    }
    None
}

/// Finds the SV module type of child instance `inst_name` inside `parent_sv`.
pub fn find_child_module_type(parent_sv: &str, inst_name: &str) -> Option<String> {
    find_child_instance(parent_sv, inst_name).map(|loc| loc.child_mod)
}

fn find_module_file_idx(translation: &Translation, sv_mod: &str) -> Option<usize> {
    let target_file = format!("{sv_mod}.sv");
    let pat_space = format!("module {sv_mod} ");
    let pat_paren = format!("module {sv_mod}(");
    let pat_hash = format!("module {sv_mod}#");
    translation.files.iter().position(|f| {
        f.name == target_file
            || f.text.contains(&pat_space)
            || f.text.contains(&pat_paren)
            || f.text.contains(&pat_hash)
    })
}

/// Injects an `output logic [width-1:0] __alchitry_dbg_tap` port and `assign` into `sv`.
fn inject_tap_port_and_assign(sv: &str, width: u32, concat_expr: &str) -> Result<String, String> {
    let (open_paren, close_paren) = find_module_port_list_parens(sv)
        .ok_or_else(|| "could not find module header port list `( ... );`".to_owned())?;
    let existing_ports = sv[open_paren + 1..close_paren].trim();
    let port_decl = if existing_ports.is_empty() {
        format!("\n    output logic [{width}-1:0] __alchitry_dbg_tap\n")
    } else {
        format!(",\n    output logic [{width}-1:0] __alchitry_dbg_tap\n")
    };

    let mut out = String::with_capacity(sv.len() + port_decl.len() + concat_expr.len() + 64);
    out.push_str(&sv[..close_paren]);
    out.push_str(&port_decl);
    out.push_str(&sv[close_paren..]);

    let endmod = out
        .rfind("endmodule")
        .ok_or_else(|| "could not find `endmodule`".to_owned())?;
    let assign_stmt = format!("    assign __alchitry_dbg_tap = {concat_expr};\n");
    out.insert_str(endmod, &assign_stmt);
    Ok(out)
}

/// Connects `.__alchitry_dbg_tap(wire_name)` on instance `inst_name` inside `parent_sv`
/// and declares `logic [width-1:0] wire_name;`.
fn connect_child_tap_in_parent(
    parent_sv: &str,
    inst_name: &str,
    wire_name: &str,
    width: u32,
) -> Result<String, String> {
    let (_, header_close) = find_module_port_list_parens(parent_sv)
        .ok_or_else(|| "could not find parent module header `( ... );`".to_owned())?;
    let semi_rel = parent_sv[header_close..]
        .find(';')
        .ok_or_else(|| "could not find `;` after parent module header".to_owned())?;
    let decl_pos = header_close + semi_rel + 1;

    let loc = find_child_instance(parent_sv, inst_name)
        .ok_or_else(|| format!("could not find instance `{inst_name}` in parent SV"))?;
    let inner_conns = parent_sv[loc.open_paren + 1..loc.close_paren].trim();
    let wire_decl = format!("\n    logic [{width}-1:0] {wire_name};\n");
    let conn = if inner_conns.is_empty() {
        format!("\n        .__alchitry_dbg_tap({wire_name})\n    ")
    } else {
        format!(",\n        .__alchitry_dbg_tap({wire_name})\n    ")
    };

    let mut out = String::with_capacity(parent_sv.len() + wire_decl.len() + conn.len() + 16);
    out.push_str(&parent_sv[..decl_pos]);
    out.push_str(&wire_decl);
    out.push_str(&parent_sv[decl_pos..loc.close_paren]);
    out.push_str(&conn);
    out.push_str(&parent_sv[loc.close_paren..]);
    Ok(out)
}

/// Redirects existing `usb_tx` drivers in `top_sv` to `__alchitry_dbg_unused_tx`
/// (declared at the start of the module body before any procedural blocks) when
/// `dbg_transport_uart` takes ownership of `usb_tx`.
fn redirect_existing_usb_tx_drivers(top_sv: &str) -> (String, bool) {
    let Some((_, header_close)) = find_module_port_list_parens(top_sv) else {
        return (top_sv.to_owned(), false);
    };
    let Some(semi_rel) = top_sv[header_close..].find(';') else {
        return (top_sv.to_owned(), false);
    };
    let body_start = header_close + semi_rel + 1;
    let header = &top_sv[..body_start];
    let body = &top_sv[body_start..];

    let mut changed = false;
    let mut new_body = String::with_capacity(body.len() + 64);
    for (idx, line) in body.split('\n').enumerate() {
        if idx > 0 {
            new_body.push('\n');
        }
        let trimmed = line.trim_start();
        let indent_len = line.len() - trimmed.len();
        let indent = &line[..indent_len];

        let replaced = if let Some(rest) = trimmed.strip_prefix("usb_tx") {
            let next = rest.as_bytes().first().copied();
            if matches!(next, Some(b' ' | b'\t' | b'=' | b'<' | b'[')) {
                changed = true;
                Some(format!("{indent}__alchitry_dbg_unused_tx{rest}"))
            } else {
                None
            }
        } else if let Some(after_assign) = trimmed.strip_prefix("assign ") {
            let after_ws = after_assign.trim_start();
            if let Some(rest) = after_ws.strip_prefix("usb_tx")
                && matches!(
                    rest.as_bytes().first().copied(),
                    Some(b' ' | b'\t' | b'=' | b'[')
                )
            {
                changed = true;
                Some(format!("{indent}assign __alchitry_dbg_unused_tx{rest}"))
            } else {
                None
            }
        } else if line.contains(".tx(usb_tx)") {
            changed = true;
            Some(line.replace(".tx(usb_tx)", ".tx(__alchitry_dbg_unused_tx)"))
        } else {
            None
        };

        match replaced {
            Some(r) => new_body.push_str(&r),
            None => new_body.push_str(line),
        }
    }

    let mut out = String::with_capacity(header.len() + new_body.len() + 48);
    out.push_str(header);
    if changed {
        out.push_str("\n    logic __alchitry_dbg_unused_tx;");
    }
    out.push_str(&new_body);
    (out, changed)
}

#[derive(Clone, Debug)]
enum PlannedExpr {
    Local(String),
    ChildSlice {
        child_mod: String,
        wire_name: String,
        lsb: u32,
        width: u32,
    },
}

impl PlannedExpr {
    fn render(&self, mod_plans: &BTreeMap<String, ModTapPlan>) -> String {
        match self {
            Self::Local(expr) => expr.clone(),
            Self::ChildSlice {
                child_mod,
                wire_name,
                lsb,
                width,
            } => {
                let total = mod_plans
                    .get(child_mod)
                    .map_or(*width, |plan| plan.total_width);
                if *lsb == 0 && *width == total {
                    wire_name.clone()
                } else if *width == 1 {
                    format!("{wire_name}[{lsb}]")
                } else {
                    format!("{wire_name}[{}:{lsb}]", lsb + width - 1)
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
struct ModTapEntry {
    lucid_path: String,
    width: u32,
    lsb: u32,
    expr: PlannedExpr,
}

#[derive(Clone, Debug, Default)]
struct ModTapPlan {
    entries: Vec<ModTapEntry>,
    total_width: u32,
    /// `(parent_mod, inst_name) -> wire_name`
    parent_connections: BTreeMap<(String, String), String>,
}

fn plan_signal_in_module(
    translation: &Translation,
    mod_name: &str,
    lucid_path: &str,
    width: u32,
    mod_plans: &mut BTreeMap<String, ModTapPlan>,
    depth: usize,
) -> Result<PlannedExpr, String> {
    if depth > 32 {
        return Err(format!(
            "exceeded maximum hierarchy depth while bubbling `{lucid_path}`"
        ));
    }
    let mod_idx = find_module_file_idx(translation, mod_name)
        .ok_or_else(|| format!("SV file for module `{mod_name}` not found in translation"))?;
    let mod_sv = &translation.files[mod_idx].text;

    if let Some((inst_cand, inner_path)) = lucid_path.split_once('.')
        && !inst_cand.contains('[')
        && let Some(child_loc) = find_child_instance(mod_sv, inst_cand)
    {
        if find_module_file_idx(translation, &child_loc.child_mod).is_some() {
            let child_mod = child_loc.child_mod;
            let existing = mod_plans.get(&child_mod).and_then(|plan| {
                plan.entries
                    .iter()
                    .find(|e| e.lucid_path == inner_path && e.width == width)
                    .map(|e| e.lsb)
            });
            let entry_lsb = if let Some(lsb) = existing {
                lsb
            } else {
                let child_expr = plan_signal_in_module(
                    translation,
                    &child_mod,
                    inner_path,
                    width,
                    mod_plans,
                    depth + 1,
                )?;
                let plan = mod_plans.entry(child_mod.clone()).or_default();
                let lsb = plan.total_width;
                plan.total_width = plan
                    .total_width
                    .checked_add(width)
                    .ok_or_else(|| "child tap bus width overflow".to_owned())?;
                plan.entries.push(ModTapEntry {
                    lucid_path: inner_path.to_owned(),
                    width,
                    lsb,
                    expr: child_expr,
                });
                lsb
            };

            let wire_name = format!("__alchitry_dbg_tap_{}", child_loc.sv_inst_name);
            mod_plans
                .entry(child_mod.clone())
                .or_default()
                .parent_connections
                .insert(
                    (mod_name.to_owned(), inst_cand.to_owned()),
                    wire_name.clone(),
                );

            return Ok(PlannedExpr::ChildSlice {
                child_mod,
                wire_name,
                lsb: entry_lsb,
                width,
            });
        }

        // External / primitive child module not in `translation.files`: only allow if
        // `NameMap` exposes a synthesized parent-level port wire (e.g. `M_inst_port`).
        let mapped_in_parent = translation
            .name_map
            .modules
            .iter()
            .find(|m| m.sv_module == mod_name)
            .is_some_and(|m| m.signals.iter().any(|s| s.lucid_name == lucid_path));
        if !mapped_in_parent {
            return Err(format!(
                "child SV file for module `{}` (instance `{inst_cand}`) not found",
                child_loc.child_mod
            ));
        }
    }

    let sv_expr = resolve_sv_signal_in_module_with_sv(
        &translation.name_map,
        mod_name,
        Some(mod_sv),
        lucid_path,
    );
    Ok(PlannedExpr::Local(sv_expr))
}

/// Returns the ordered list of built-in library component paths required for the
/// given debugger profile and transport.
pub fn required_debugger_components(
    profile: InstrumentProfile,
    transport: InstrumentTransport,
) -> Vec<&'static str> {
    let mut required_components = vec![
        "Debug/dbg_defs.luc",
        "Debug/dbg_reg_bank.luc",
        "Debug/dbg_mem_ctrl.luc",
        "Memory/simple_dual_port_ram.v",
    ];
    match profile {
        InstrumentProfile::Simple => {
            required_components
                .extend(["Debug/dbg_trigger_basic.luc", "Debug/dbg_core_simple.luc"]);
        }
        InstrumentProfile::Balanced => {
            required_components.extend([
                "Debug/dbg_trigger_basic.luc",
                "Debug/dbg_compactor.luc",
                "Debug/dbg_packer_pow2.luc",
                "Debug/dbg_word_rle.luc",
                "Debug/dbg_rle_coalescer.luc",
                "Debug/dbg_core_balanced.luc",
            ]);
        }
        InstrumentProfile::Full => {
            required_components.extend([
                "Debug/dbg_trigger_adv.luc",
                "Debug/dbg_compactor.luc",
                "Debug/dbg_rle_framer.luc",
                "Debug/dbg_bit_packer.luc",
                "Debug/dbg_width_gearbox.luc",
                "Debug/dbg_core_full.luc",
            ]);
        }
    }
    match transport {
        InstrumentTransport::Jtag { .. } => {
            required_components.extend([
                "Primitives/bscane2.v",
                "Memory/async_fifo.luc",
                "Debug/dbg_jtag_tap_bridge.luc",
                "Debug/dbg_transport_jtag.luc",
            ]);
        }
        InstrumentTransport::Uart { .. } => {
            required_components.extend([
                "Interfaces/uart_rx.luc",
                "Interfaces/uart_tx.luc",
                "Debug/dbg_transport_uart.luc",
            ]);
        }
        InstrumentTransport::Spi => {
            required_components.extend([
                "Interfaces/spi_peripheral.luc",
                "Debug/dbg_transport_spi.luc",
            ]);
        }
        InstrumentTransport::Ft => {
            required_components.push("Debug/dbg_transport_ft.luc");
        }
    }
    required_components
}

fn param_min_u64(val: u64) -> lucid_analysis::value::Value {
    let int = num_bigint::BigInt::from(val);
    let width = lucid_analysis::value::BitList::minimum_bits(&int);
    lucid_analysis::value::Value::Bits(lucid_analysis::value::BitList::from_bigint(
        &int, width, false,
    ))
}

fn param_u32(val: u32) -> lucid_analysis::value::Value {
    let int = num_bigint::BigInt::from(val);
    lucid_analysis::value::Value::Bits(lucid_analysis::value::BitList::from_bigint(&int, 32, false))
}

/// Returns the concrete [`crate::ExternalLucidInstance`] descriptors for the
/// debugger core and transport that [`instrument_translation`] will instantiate
/// in `spec.top_module`, so `lucid_sv` monomorphization emits matching
/// specializations and SystemVerilog dispatch wrappers.
pub fn debugger_external_instances(
    spec: &DebugInstrumentSpec,
    probe_width: u32,
    capture_width: u32,
) -> Vec<crate::ExternalLucidInstance> {
    let hash_lo = (spec.schema_hash & 0xFFFF_FFFF) as u32;
    let hash_hi = (spec.schema_hash >> 32) as u32;

    let core = match spec.profile {
        InstrumentProfile::Simple => crate::ExternalLucidInstance {
            module: "dbg_core_simple".to_owned(),
            params: vec![
                (
                    "PROBE_WIDTH".to_owned(),
                    param_min_u64(u64::from(probe_width)),
                ),
                (
                    "RAM_DEPTH".to_owned(),
                    param_min_u64(u64::from(spec.ram_depth)),
                ),
                ("SCHEMA_HASH_LO".to_owned(), param_u32(hash_lo)),
                ("SCHEMA_HASH_HI".to_owned(), param_u32(hash_hi)),
            ],
        },
        InstrumentProfile::Balanced => crate::ExternalLucidInstance {
            module: "dbg_core_balanced".to_owned(),
            params: vec![
                (
                    "PROBE_WIDTH".to_owned(),
                    param_min_u64(u64::from(probe_width)),
                ),
                (
                    "RAM_DEPTH".to_owned(),
                    param_min_u64(u64::from(spec.ram_depth)),
                ),
                (
                    "TAG_WIDTH".to_owned(),
                    param_min_u64(u64::from(
                        spec.ram_width.saturating_sub(probe_width).clamp(4, 16),
                    )),
                ),
                ("SCHEMA_HASH_LO".to_owned(), param_u32(hash_lo)),
                ("SCHEMA_HASH_HI".to_owned(), param_u32(hash_hi)),
            ],
        },
        InstrumentProfile::Full => crate::ExternalLucidInstance {
            module: "dbg_core_full".to_owned(),
            params: vec![
                (
                    "PROBE_WIDTH".to_owned(),
                    param_min_u64(u64::from(probe_width)),
                ),
                (
                    "CAPTURE_WIDTH".to_owned(),
                    param_min_u64(u64::from(capture_width)),
                ),
                (
                    "RAM_WIDTH".to_owned(),
                    param_min_u64(u64::from(spec.ram_width)),
                ),
                (
                    "RAM_DEPTH".to_owned(),
                    param_min_u64(u64::from(spec.ram_depth)),
                ),
                (
                    "PAGE_WORDS".to_owned(),
                    param_min_u64(u64::from(spec.page_words)),
                ),
                ("SCHEMA_HASH_LO".to_owned(), param_u32(hash_lo)),
                ("SCHEMA_HASH_HI".to_owned(), param_u32(hash_hi)),
            ],
        },
    };

    let cfg_fifo_depth = recommended_cfg_fifo_depth(spec.profile, probe_width);
    let transport = match spec.transport {
        InstrumentTransport::Jtag { chain } => crate::ExternalLucidInstance {
            module: "dbg_transport_jtag".to_owned(),
            params: vec![
                ("JTAG_CHAIN".to_owned(), param_min_u64(u64::from(chain))),
                (
                    "CFG_FIFO_DEPTH".to_owned(),
                    param_min_u64(u64::from(cfg_fifo_depth)),
                ),
            ],
        },
        InstrumentTransport::Uart { clk_freq_hz, baud } => crate::ExternalLucidInstance {
            module: "dbg_transport_uart".to_owned(),
            params: vec![
                ("CLK_FREQ".to_owned(), param_min_u64(clk_freq_hz)),
                ("BAUD".to_owned(), param_min_u64(u64::from(baud))),
            ],
        },
        InstrumentTransport::Spi => crate::ExternalLucidInstance {
            module: "dbg_transport_spi".to_owned(),
            params: Vec::new(),
        },
        InstrumentTransport::Ft => crate::ExternalLucidInstance {
            module: "dbg_transport_ft".to_owned(),
            params: Vec::new(),
        },
    };

    vec![core, transport]
}

/// Applies signal bubbling and top-level hardware debugger instantiation to a
/// [`Translation`] in-place.
pub fn instrument_translation(
    translation: &mut Translation,
    spec: &DebugInstrumentSpec,
) -> Result<InstrumentedResult, String> {
    if spec.signals.is_empty() {
        return Err("cannot instrument debugger with zero tapped signals".to_owned());
    }
    if spec.signals.iter().any(|s| s.width == 0) {
        return Err("every tapped debugger signal must have width >= 1".to_owned());
    }
    if spec.ram_depth < 16 || spec.ram_depth > 32_768 || !spec.ram_depth.is_power_of_two() {
        return Err(format!(
            "debugger ram_depth ({}) must be a power of two in 16..=32768",
            spec.ram_depth
        ));
    }

    let total_width: u32 = spec
        .signals
        .iter()
        .try_fold(0u32, |acc, s| acc.checked_add(s.width))
        .ok_or_else(|| "tapped probe bus width overflow".to_owned())?;
    if total_width == 0 {
        return Err("total tapped probe width must be > 0".to_owned());
    }

    let (probe_width, capture_width) = match spec.profile {
        InstrumentProfile::Simple => {
            if total_width > 255 {
                return Err(format!(
                    "Simple profile total probe width ({total_width}) exceeds maximum 255 bits"
                ));
            }
            (total_width, total_width)
        }
        InstrumentProfile::Balanced => {
            if total_width > 128 {
                return Err(format!(
                    "Balanced profile total probe width ({total_width}) exceeds maximum 128 bits"
                ));
            }
            let pw = total_width.max(2).next_power_of_two();
            (pw, pw)
        }
        InstrumentProfile::Full => {
            if total_width > 256 {
                return Err(format!(
                    "Full profile total probe width ({total_width}) exceeds maximum 256 bits"
                ));
            }
            let pw = total_width.max(2);
            let cw = match spec.capture_width {
                Some(0) => return Err("Full profile capture_width must be >= 1".to_owned()),
                Some(c) if c > 128 => {
                    return Err(format!(
                        "Full profile capture_width ({c}) exceeds maximum 128 bits"
                    ));
                }
                Some(c) => c.min(pw),
                None => pw.min(128),
            };
            if spec.ram_width < cw + 4 || spec.ram_width > 144 {
                return Err(format!(
                    "Full profile ram_width ({}) must be in {}..=144",
                    spec.ram_width,
                    cw + 4
                ));
            }
            if spec.page_words < 4
                || spec.page_words > 128
                || !spec.page_words.is_power_of_two()
                || spec.page_words > spec.ram_depth
            {
                return Err(format!(
                    "Full profile page_words ({}) must be a power of two in 4..={}",
                    spec.page_words,
                    spec.ram_depth.min(128)
                ));
            }
            (pw, cw)
        }
    };

    let top_file_idx = find_module_file_idx(translation, &spec.top_module)
        .ok_or_else(|| format!("top module `{}` not found in translation", spec.top_module))?;

    // Pass 1: Recursively plan signal taps across the hierarchy while preserving exact `spec.signals` LSB order.
    let mut mod_plans: BTreeMap<String, ModTapPlan> = BTreeMap::new();
    let mut top_planned: Vec<PlannedExpr> = Vec::with_capacity(spec.signals.len());
    for sig in &spec.signals {
        let expr = plan_signal_in_module(
            translation,
            &spec.top_module,
            &sig.lucid_path,
            sig.width,
            &mut mod_plans,
            0,
        )?;
        top_planned.push(expr);
    }

    // Pass 2a: Connect `.__alchitry_dbg_tap(...)` wires in every parent module (at most once per instance).
    for plan in mod_plans.values() {
        let child_width = plan.total_width;
        for ((parent_mod, inst_name), wire_name) in &plan.parent_connections {
            let parent_idx = find_module_file_idx(translation, parent_mod)
                .ok_or_else(|| format!("parent SV file for module `{parent_mod}` not found"))?;
            let updated_parent = connect_child_tap_in_parent(
                &translation.files[parent_idx].text,
                inst_name,
                wire_name,
                child_width,
            )?;
            translation.files[parent_idx].text = updated_parent;
        }
    }

    // Pass 2b: Inject `output logic [W-1:0] __alchitry_dbg_tap` and `assign` into each tapped child module (once per module).
    for (child_mod, plan) in &mod_plans {
        let child_idx = find_module_file_idx(translation, child_mod)
            .ok_or_else(|| format!("child SV file for module `{child_mod}` not found"))?;
        let mut child_terms: Vec<String> = plan
            .entries
            .iter()
            .rev()
            .map(|entry| entry.expr.render(&mod_plans))
            .collect();
        let concat_expr = if child_terms.len() == 1 {
            child_terms.remove(0)
        } else {
            format!("{{{}}}", child_terms.join(", "))
        };
        let updated_child = inject_tap_port_and_assign(
            &translation.files[child_idx].text,
            plan.total_width,
            &concat_expr,
        )?;
        translation.files[child_idx].text = updated_child;
    }

    // Build top-level probe bus (LSB-first signal order -> MSB-first SV concatenation)
    let mut sv_terms: Vec<String> = top_planned
        .iter()
        .rev()
        .map(|expr| expr.render(&mod_plans))
        .collect();
    if probe_width > total_width {
        let pad = probe_width - total_width;
        sv_terms.insert(0, format!("{pad}'d0"));
    }
    let bus_expr = format!("{{{}}}", sv_terms.join(", "));

    let top_sv_snapshot = &translation.files[top_file_idx].text;
    let clk_sv = resolve_sv_signal_in_module_with_sv(
        &translation.name_map,
        &spec.top_module,
        Some(top_sv_snapshot),
        &spec.clock_lucid,
    );
    let rst_sv = spec
        .reset_lucid
        .as_deref()
        .map(|r| {
            resolve_sv_signal_in_module_with_sv(
                &translation.name_map,
                &spec.top_module,
                Some(top_sv_snapshot),
                r,
            )
        })
        .unwrap_or_else(|| "1'b0".to_owned());

    if matches!(spec.transport, InstrumentTransport::Uart { .. }) {
        let (redirected, changed) =
            redirect_existing_usb_tx_drivers(&translation.files[top_file_idx].text);
        if changed {
            translation.files[top_file_idx].text = redirected;
        }
    }

    let hash_lo = (spec.schema_hash & 0xFFFF_FFFF) as u32;
    let hash_hi = ((spec.schema_hash >> 32) & 0xFFFF_FFFF) as u32;

    let core_inst = match spec.profile {
        InstrumentProfile::Simple => format!(
            "    dbg_core_simple #(\n        .PROBE_WIDTH({probe_width}),\n        .RAM_DEPTH({}),\n        .SCHEMA_HASH_LO(32'h{hash_lo:08X}),\n        .SCHEMA_HASH_HI(32'h{hash_hi:08X})\n    ) __alchitry_dbg_core (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .data(__alchitry_dbg_bus),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n",
            spec.ram_depth
        ),
        InstrumentProfile::Balanced => format!(
            "    dbg_core_balanced #(\n        .PROBE_WIDTH({probe_width}),\n        .RAM_DEPTH({}),\n        .TAG_WIDTH({}),\n        .SCHEMA_HASH_LO(32'h{hash_lo:08X}),\n        .SCHEMA_HASH_HI(32'h{hash_hi:08X})\n    ) __alchitry_dbg_core (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .data(__alchitry_dbg_bus),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n",
            spec.ram_depth,
            spec.ram_width.saturating_sub(probe_width).clamp(4, 16)
        ),
        InstrumentProfile::Full => format!(
            "    dbg_core_full #(\n        .PROBE_WIDTH({probe_width}),\n        .CAPTURE_WIDTH({capture_width}),\n        .RAM_WIDTH({}),\n        .RAM_DEPTH({}),\n        .PAGE_WORDS({}),\n        .SCHEMA_HASH_LO(32'h{hash_lo:08X}),\n        .SCHEMA_HASH_HI(32'h{hash_hi:08X})\n    ) __alchitry_dbg_core (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .data(__alchitry_dbg_bus),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n",
            spec.ram_width, spec.ram_depth, spec.page_words
        ),
    };

    let cfg_fifo_depth = recommended_cfg_fifo_depth(spec.profile, probe_width);
    let transport_inst = match spec.transport {
        InstrumentTransport::Jtag { chain } => format!(
            "    dbg_transport_jtag #(\n        .JTAG_CHAIN({chain}),\n        .CFG_FIFO_DEPTH({cfg_fifo_depth})\n    ) __alchitry_dbg_transport (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n"
        ),
        InstrumentTransport::Uart { clk_freq_hz, baud } => format!(
            "    // Connect rx/tx to your board UART pins or top-level ports\n    dbg_transport_uart #(\n        .CLK_FREQ({clk_freq_hz}),\n        .BAUD({baud})\n    ) __alchitry_dbg_transport (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .rx(usb_rx),\n        .tx(usb_tx),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n"
        ),
        InstrumentTransport::Spi => format!(
            "    dbg_transport_spi __alchitry_dbg_transport (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .sck(dbg_sck),\n        .mosi(dbg_mosi),\n        .miso(dbg_miso),\n        .cs_n(dbg_cs_n),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n"
        ),
        InstrumentTransport::Ft => format!(
            "    dbg_transport_ft __alchitry_dbg_transport (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .ft_rxf_n(ft_rxf_n),\n        .ft_txe_n(ft_txe_n),\n        .ft_rd_n(ft_rd_n),\n        .ft_wr_n(ft_wr_n),\n        .ft_data_in(ft_data_in),\n        .ft_data_out(ft_data_out),\n        .ft_oe(ft_oe),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n"
        ),
    };

    let has_dbg_globals = translation
        .files
        .iter()
        .any(|f| f.name == "lucid_globals.sv" && f.text.contains("T_DbgDefs_reg_req"));
    let (t_req, t_resp, t_cfg, t_stream) = if has_dbg_globals {
        (
            "lucid_globals::T_DbgDefs_reg_req",
            "lucid_globals::T_DbgDefs_reg_resp",
            "lucid_globals::T_DbgDefs_cfg_shift",
            "lucid_globals::T_DbgDefs_stream_out",
        )
    } else {
        (
            "logic [41:0]",
            "logic [32:0]",
            "logic [1:0]",
            "logic [52:0]",
        )
    };

    let glue = format!(
        "\n    // --- Alchitry In-Chip Hardware Debugger Auto-Instrumentation ---\n    logic [{probe_width}-1:0] __alchitry_dbg_bus;\n    assign __alchitry_dbg_bus = {bus_expr};\n    {t_req} __alchitry_dbg_reg_req;\n    {t_resp} __alchitry_dbg_reg_resp;\n    {t_cfg} __alchitry_dbg_cfg_shift;\n    {t_stream} __alchitry_dbg_stream_out;\n    logic __alchitry_dbg_stream_ready;\n{core_inst}{transport_inst}"
    );

    let top_sv = &mut translation.files[top_file_idx].text;
    let endmod = top_sv
        .rfind("endmodule")
        .ok_or_else(|| "could not find `endmodule` in top SV".to_owned())?;
    top_sv.insert_str(endmod, &glue);

    let required_components = required_debugger_components(spec.profile, spec.transport);

    Ok(InstrumentedResult {
        probe_width,
        capture_width,
        required_components,
    })
}

/// Computes the minimum power-of-2 `CFG_FIFO_DEPTH` (at least 16) so a full
/// serial config burst fits without dropping bytes even when `TCK > clk`.
pub fn recommended_cfg_fifo_depth(profile: InstrumentProfile, probe_width: u32) -> u32 {
    let w = probe_width.max(1);
    let comp_bits = |width: u32| -> u32 {
        if width <= 1 {
            return 0;
        }
        let stages = u32::BITS - (width - 1).leading_zeros();
        stages * width - ((1u32 << stages) - 1)
    };
    let total_bits = match profile {
        InstrumentProfile::Simple => w * 3,
        InstrumentProfile::Balanced => w * 3 + comp_bits(w),
        InstrumentProfile::Full => w * 9 + comp_bits(w),
    };
    let payload_bytes = total_bits.div_ceil(8);
    // `async_fifo` holds ENTRIES - 1 items before `full` asserts.
    (payload_bytes + 1).next_power_of_two().clamp(16, 1024)
}

/// Generates Vivado XDC timing constraints for the `BSCANE2` JTAG clock domain,
/// closed-loop status-flag handshake, bidirectional `async_fifo` Gray-code CDC
/// pointers, and `async_fifo` RAM storage-to-read-register data paths inside
/// `dbg_jtag_tap_bridge`.
pub fn generate_vivado_debugger_xdc(tck_max_mhz: f64) -> String {
    let period_ns = 1000.0 / tck_max_mhz.max(1.0);
    format!(
        "# Alchitry In-Chip Hardware Debugger CDC & JTAG Constraints\n\
         create_clock -name alchitry_dbg_tck -period {period_ns:.3} [get_pins -hier -filter {{NAME =~ *bscan*/TCK}}]\n\
         set_property -quiet ASYNC_REG TRUE [get_cells -quiet -hier -filter {{NAME =~ *flags_req_s* || NAME =~ *flags_ack_s*}}]\n\
         set_property -quiet ASYNC_REG TRUE [get_cells -quiet -hier -filter {{NAME =~ *cmd_fifo*wsync* || NAME =~ *cmd_fifo*rsync* || NAME =~ *resp_fifo*wsync* || NAME =~ *resp_fifo*rsync* || NAME =~ *cfg_fifo*wsync* || NAME =~ *cfg_fifo*rsync* || NAME =~ *stream_fifo*wsync* || NAME =~ *stream_fifo*rsync*}}]\n\
         set_false_path -quiet -to [get_cells -quiet -hier -filter {{NAME =~ *flags_req_s0*}}]\n\
         set_false_path -quiet -to [get_cells -quiet -hier -filter {{NAME =~ *flags_ack_s0*}}]\n\
         set_false_path -quiet -from [get_cells -quiet -hier -filter {{NAME =~ *flags_hold*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *flags_tck*}}]\n\
         set_max_delay -quiet -datapath_only -from [get_cells -quiet -hier -filter {{NAME =~ *cmd_fifo*gwsync*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *cmd_fifo*rsync*}}] 10.0\n\
         set_max_delay -quiet -datapath_only -from [get_cells -quiet -hier -filter {{NAME =~ *cmd_fifo*grsync*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *cmd_fifo*wsync*}}] 10.0\n\
         set_max_delay -quiet -datapath_only -from [get_cells -quiet -hier -filter {{NAME =~ *resp_fifo*gwsync*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *resp_fifo*rsync*}}] 10.0\n\
         set_max_delay -quiet -datapath_only -from [get_cells -quiet -hier -filter {{NAME =~ *resp_fifo*grsync*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *resp_fifo*wsync*}}] 10.0\n\
         set_max_delay -quiet -datapath_only -from [get_cells -quiet -hier -filter {{NAME =~ *cfg_fifo*gwsync*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *cfg_fifo*rsync*}}] 10.0\n\
         set_max_delay -quiet -datapath_only -from [get_cells -quiet -hier -filter {{NAME =~ *cfg_fifo*grsync*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *cfg_fifo*wsync*}}] 10.0\n\
         set_max_delay -quiet -datapath_only -from [get_cells -quiet -hier -filter {{NAME =~ *stream_fifo*gwsync*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *stream_fifo*rsync*}}] 10.0\n\
         set_max_delay -quiet -datapath_only -from [get_cells -quiet -hier -filter {{NAME =~ *stream_fifo*grsync*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *stream_fifo*wsync*}}] 10.0\n\
         set_false_path -quiet -from [get_cells -quiet -hier -filter {{NAME =~ *cmd_fifo*ram*mem_reg*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *cmd_fifo*ram*read_data_reg*}}]\n\
         set_false_path -quiet -from [get_cells -quiet -hier -filter {{NAME =~ *resp_fifo*ram*mem_reg*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *resp_fifo*ram*read_data_reg*}}]\n\
         set_false_path -quiet -from [get_cells -quiet -hier -filter {{NAME =~ *cfg_fifo*ram*mem_reg*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *cfg_fifo*ram*read_data_reg*}}]\n\
         set_false_path -quiet -from [get_cells -quiet -hier -filter {{NAME =~ *stream_fifo*ram*mem_reg*}}] -to [get_cells -quiet -hier -filter {{NAME =~ *stream_fifo*ram*read_data_reg*}}]\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ModuleName, SignalName, SvFile};

    #[test]
    fn bubbles_child_signals_and_instantiates_debugger_core_in_top() {
        let mut translation = Translation {
            files: vec![
                SvFile {
                    name: "alchitry_top.sv".into(),
                    text: "module alchitry_top (\n    input logic clk,\n    input logic rst,\n    output logic [7:0] led\n);\n    logic [7:0] D_ctr_q;\n    child_mod sub (\n        .clk(clk)\n    );\nendmodule\n"
                        .into(),
                },
                SvFile {
                    name: "child_mod.sv".into(),
                    text: "module child_mod (\n    input logic clk\n);\n    logic [3:0] D_inner_q;\nendmodule\n"
                        .into(),
                },
            ],
            name_map: NameMap {
                modules: vec![
                    ModuleName {
                        lucid_module: "alchitry_top".into(),
                        lucid_file: "alchitry_top.luc".into(),
                        sv_module: "alchitry_top".into(),
                        sv_file: "alchitry_top.sv".into(),
                        signals: vec![SignalName {
                            lucid_name: "ctr.q".into(),
                            sv_name: "D_ctr_q".into(),
                            kind: "DffQ".into(),
                            start: 0,
                            end: 0,
                            shape: None,
                            dims: vec![8],
                        }],
                        instances: vec![crate::InstanceName {
                            lucid_name: "sub".into(),
                            sv_name: "sub".into(),
                            lucid_module: "child_mod".into(),
                            sv_module: "child_mod".into(),
                            array_dims: 0,
                            start: 0,
                            end: 0,
                        }],
                        timing_constraints: Vec::new(),
                    },
                    ModuleName {
                        lucid_module: "child_mod".into(),
                        lucid_file: "child_mod.luc".into(),
                        sv_module: "child_mod".into(),
                        sv_file: "child_mod.sv".into(),
                        signals: vec![SignalName {
                            lucid_name: "inner.q".into(),
                            sv_name: "D_inner_q".into(),
                            kind: "DffQ".into(),
                            start: 0,
                            end: 0,
                            shape: None,
                            dims: vec![4],
                        }],
                        instances: Vec::new(),
                        timing_constraints: Vec::new(),
                    },
                ],
            },
            diagnostics: Vec::new(),
            hls_reports: Vec::new(),
        };

        let spec = DebugInstrumentSpec {
            top_module: "alchitry_top".into(),
            clock_lucid: "clk".into(),
            reset_lucid: Some("rst".into()),
            profile: InstrumentProfile::Balanced,
            transport: InstrumentTransport::Jtag { chain: 4 },
            capture_width: None,
            ram_width: 24,
            ram_depth: 256,
            page_words: 0,
            schema_hash: 0x1122_3344_5566_7788,
            signals: vec![
                TappedSignal {
                    lucid_path: "ctr.q".into(),
                    width: 8,
                },
                TappedSignal {
                    lucid_path: "sub.inner.q".into(),
                    width: 4,
                },
            ],
        };

        let res = instrument_translation(&mut translation, &spec).unwrap();
        assert_eq!(res.probe_width, 16); // rounded to pow2 for Balanced
        assert!(
            translation.files[1]
                .text
                .contains("output logic [4-1:0] __alchitry_dbg_tap")
        );
        assert!(
            translation.files[1]
                .text
                .contains("assign __alchitry_dbg_tap = D_inner_q;")
        );
        assert!(
            translation.files[0]
                .text
                .contains(".__alchitry_dbg_tap(__alchitry_dbg_tap_sub)")
        );
        assert!(translation.files[0].text.contains("dbg_core_balanced"));
        assert!(translation.files[0].text.contains("dbg_transport_jtag"));
        assert!(translation.files[0].text.contains(".JTAG_CHAIN(4)"));
        assert!(generate_vivado_debugger_xdc(30.0).contains("alchitry_dbg_tck"));
    }

    #[test]
    fn preserves_manifest_lsb_order_across_interleaved_child_and_top_signals() {
        let mut translation = Translation {
            files: vec![
                SvFile {
                    name: "alchitry_top.sv".into(),
                    text: "module alchitry_top (\n    input logic clk\n);\n    logic [7:0] D_ctr_q;\n    sub_z z_sub (\n        .clk(clk)\n    );\n    sub_a a_sub (\n        .clk(clk)\n    );\nendmodule\n"
                        .into(),
                },
                SvFile {
                    name: "sub_z.sv".into(),
                    text: "module sub_z (\n    input logic clk\n);\n    logic [3:0] sig_z;\nendmodule\n"
                        .into(),
                },
                SvFile {
                    name: "sub_a.sv".into(),
                    text: "module sub_a (\n    input logic clk\n);\n    logic [3:0] sig_a;\nendmodule\n"
                        .into(),
                },
            ],
            name_map: NameMap::default(),
            diagnostics: Vec::new(),
            hls_reports: Vec::new(),
        };

        // Signal order (LSB -> MSB):
        //   [3:0]   = z_sub.sig_z
        //   [11:4]  = ctr.q
        //   [15:12] = a_sub.sig_a
        // SV MSB-first concatenation MUST therefore order: a_sub, then D_ctr_q, then z_sub.
        let spec = DebugInstrumentSpec {
            top_module: "alchitry_top".into(),
            clock_lucid: "clk".into(),
            reset_lucid: None,
            profile: InstrumentProfile::Simple,
            transport: InstrumentTransport::Jtag { chain: 4 },
            capture_width: None,
            ram_width: 16,
            ram_depth: 64,
            page_words: 0,
            schema_hash: 0,
            signals: vec![
                TappedSignal {
                    lucid_path: "z_sub.sig_z".into(),
                    width: 4,
                },
                TappedSignal {
                    lucid_path: "ctr.q".into(),
                    width: 8,
                },
                TappedSignal {
                    lucid_path: "a_sub.sig_a".into(),
                    width: 4,
                },
            ],
        };

        instrument_translation(&mut translation, &spec).unwrap();
        let top = &translation.files[0].text;
        let assign_line = top
            .lines()
            .find(|l| l.contains("assign __alchitry_dbg_bus ="))
            .expect("missing __alchitry_dbg_bus assign");
        let pos_a = assign_line.find("a_sub").expect("missing a_sub tap");
        let pos_ctr = assign_line.find("D_ctr_q").expect("missing D_ctr_q");
        let pos_z = assign_line.find("z_sub").expect("missing z_sub tap");
        assert!(
            pos_a < pos_ctr && pos_ctr < pos_z,
            "MSB-to-LSB concatenation order did not match manifest LSB order: {assign_line}"
        );
    }

    #[test]
    fn deduplicates_tap_port_when_multiple_instances_of_same_child_module_are_tapped() {
        let mut translation = Translation {
            files: vec![
                SvFile {
                    name: "alchitry_top.sv".into(),
                    text: "module alchitry_top (\n    input logic clk\n);\n    child_mod u0 (\n        .clk(clk)\n    );\n    child_mod u1 (\n        .clk(clk)\n    );\nendmodule\n"
                        .into(),
                },
                SvFile {
                    name: "child_mod.sv".into(),
                    text: "module child_mod (\n    input logic clk\n);\n    logic [3:0] D_inner_q;\nendmodule\n"
                        .into(),
                },
            ],
            name_map: NameMap::default(),
            diagnostics: Vec::new(),
            hls_reports: Vec::new(),
        };

        let spec = DebugInstrumentSpec {
            top_module: "alchitry_top".into(),
            clock_lucid: "clk".into(),
            reset_lucid: None,
            profile: InstrumentProfile::Simple,
            transport: InstrumentTransport::Jtag { chain: 4 },
            capture_width: None,
            ram_width: 8,
            ram_depth: 64,
            page_words: 0,
            schema_hash: 0,
            signals: vec![
                TappedSignal {
                    lucid_path: "u0.inner.q".into(),
                    width: 4,
                },
                TappedSignal {
                    lucid_path: "u1.inner.q".into(),
                    width: 4,
                },
            ],
        };

        instrument_translation(&mut translation, &spec).unwrap();
        let child_sv = &translation.files[1].text;
        assert_eq!(
            child_sv.matches("output logic").count(),
            1,
            "child_mod.sv received duplicate __alchitry_dbg_tap ports:\n{child_sv}"
        );
        assert_eq!(
            child_sv.matches("assign __alchitry_dbg_tap").count(),
            1,
            "child_mod.sv received duplicate __alchitry_dbg_tap assigns:\n{child_sv}"
        );
    }

    #[test]
    fn supports_multihop_bubbling_child_q_port_dff_slice_and_spi_xdc_fixes() {
        let mut translation = Translation {
            files: vec![
                SvFile {
                    name: "alchitry_top.sv".into(),
                    text: "module alchitry_top (\n    input logic clk\n);\n    logic [7:0] D_ctr_q;\n    mid_mod mid (\n        .clk(clk)\n    );\n    ff_mod #(.W(1)) u_ff ();\nendmodule\n"
                        .into(),
                },
                SvFile {
                    name: "mid_mod.sv".into(),
                    text: "module mid_mod (\n    input logic clk\n);\n    leaf_mod #(.W(4)) leaf (\n        .clk(clk)\n    );\nendmodule\n"
                        .into(),
                },
                SvFile {
                    name: "leaf_mod.sv".into(),
                    text: "module leaf_mod #(\n    parameter W = 4\n) (\n    input logic clk\n);\n    logic [3:0] D_acc_q;\nendmodule\n"
                        .into(),
                },
                SvFile {
                    name: "ff_mod.sv".into(),
                    text: "module ff_mod #(\n    parameter W = 1\n) ();\n    logic q;\nendmodule\n"
                        .into(),
                },
            ],
            name_map: NameMap::default(),
            diagnostics: Vec::new(),
            hls_reports: Vec::new(),
        };

        let spec = DebugInstrumentSpec {
            top_module: "alchitry_top".into(),
            clock_lucid: "clk".into(),
            reset_lucid: None,
            profile: InstrumentProfile::Simple,
            transport: InstrumentTransport::Spi,
            capture_width: None,
            ram_width: 9,
            ram_depth: 64,
            page_words: 0,
            schema_hash: 0,
            signals: vec![
                TappedSignal {
                    lucid_path: "mid.leaf.acc.q".into(),
                    width: 4,
                },
                TappedSignal {
                    lucid_path: "u_ff.q".into(),
                    width: 1,
                },
                TappedSignal {
                    lucid_path: "ctr.q[3:0]".into(),
                    width: 4,
                },
            ],
        };

        let res = instrument_translation(&mut translation, &spec).unwrap();
        assert!(
            res.required_components
                .contains(&"Interfaces/spi_peripheral.luc"),
            "SPI instrumentation omitted spi_peripheral.luc"
        );
        assert!(
            translation.files[2]
                .text
                .contains("assign __alchitry_dbg_tap = D_acc_q;"),
            "2-hop leaf_mod was not instrumented:\n{}",
            translation.files[2].text
        );
        assert!(
            !translation.files[3].text.contains("(,"),
            "zero-port ff_mod emitted invalid leading comma:\n{}",
            translation.files[3].text
        );
        assert!(
            !translation.files[0].text.contains("D_u_ff_q"),
            "child signal `u_ff.q` was misclassified as top-level DFF `D_u_ff_q`:\n{}",
            translation.files[0].text
        );
        assert!(
            translation.files[0].text.contains("D_ctr_q[3:0]"),
            "DFF slice `ctr.q[3:0]` was not resolved to `D_ctr_q[3:0]`:\n{}",
            translation.files[0].text
        );

        let xdc = generate_vivado_debugger_xdc(30.0);
        assert!(
            xdc.contains("grsync") && xdc.contains("wsync"),
            "Vivado XDC omitted reverse Gray-code CDC paths:\n{xdc}"
        );
        assert!(
            !xdc.contains("set_clock_groups -asynchronous"),
            "Vivado XDC must not override set_max_delay with set_clock_groups -asynchronous:\n{xdc}"
        );
    }

    #[test]
    fn rejects_invalid_rtl_widths_and_avoids_uart_usb_tx_multidriver() {
        let make_tr = || {
            Translation {
            files: vec![SvFile {
                name: "alchitry_top.sv".into(),
                text: "module alchitry_top (\n    input logic clk,\n    input logic usb_rx,\n    output logic usb_tx\n);\n    logic [129:0] wide;\n    always_comb begin\n        usb_tx = usb_rx;\n    end\nendmodule\n"
                    .into(),
            }],
            name_map: NameMap::default(),
            diagnostics: Vec::new(),
            hls_reports: Vec::new(),
        }
        };

        // 130-bit Balanced rounds to 256, exceeding dbg_word_rle DATA_WIDTH<=240 and dbg_reg_bank RAM_WIDTH<=255
        let mut tr_wide = make_tr();
        let bad_balanced = DebugInstrumentSpec {
            top_module: "alchitry_top".into(),
            clock_lucid: "clk".into(),
            reset_lucid: None,
            profile: InstrumentProfile::Balanced,
            transport: InstrumentTransport::Jtag { chain: 4 },
            capture_width: None,
            ram_width: 264,
            ram_depth: 256,
            page_words: 0,
            schema_hash: 0,
            signals: vec![TappedSignal {
                lucid_path: "wide".into(),
                width: 130,
            }],
        };
        assert!(instrument_translation(&mut tr_wide, &bad_balanced).is_err());

        // UART transport on standard Alchitry top with `usb_tx = usb_rx;` must not leave two drivers on `usb_tx`
        let mut tr_uart = make_tr();
        let uart_spec = DebugInstrumentSpec {
            top_module: "alchitry_top".into(),
            clock_lucid: "clk".into(),
            reset_lucid: None,
            profile: InstrumentProfile::Simple,
            transport: InstrumentTransport::Uart {
                clk_freq_hz: 100_000_000,
                baud: 1_000_000,
            },
            capture_width: None,
            ram_width: 8,
            ram_depth: 64,
            page_words: 0,
            schema_hash: 0,
            signals: vec![TappedSignal {
                lucid_path: "wide[7:0]".into(),
                width: 8,
            }],
        };
        instrument_translation(&mut tr_uart, &uart_spec).unwrap();
        let top_sv = &tr_uart.files[0].text;
        assert!(
            !(top_sv.contains("usb_tx =") && top_sv.contains(".tx(usb_tx)")),
            "UART instrumentation left procedural `usb_tx =` colliding with `.tx(usb_tx)`:\n{top_sv}"
        );
    }

    #[test]
    fn sizes_cfg_fifo_depth_and_emits_async_fifo_ram_xdc_constraints() {
        assert_eq!(
            recommended_cfg_fifo_depth(InstrumentProfile::Simple, 16),
            16
        );
        assert_eq!(
            recommended_cfg_fifo_depth(InstrumentProfile::Balanced, 64),
            128
        );
        assert_eq!(recommended_cfg_fifo_depth(InstrumentProfile::Full, 64), 128);
        assert_eq!(
            recommended_cfg_fifo_depth(InstrumentProfile::Full, 128),
            256
        );
        assert_eq!(
            recommended_cfg_fifo_depth(InstrumentProfile::Full, 256),
            1024
        );

        let xdc = generate_vivado_debugger_xdc(30.0);
        assert!(!xdc.contains("set_clock_groups"));
        assert!(xdc.contains("ASYNC_REG TRUE"));
        for fifo in ["cmd_fifo", "resp_fifo", "cfg_fifo", "stream_fifo"] {
            assert!(
                xdc.contains(&format!("*{fifo}*ram*mem_reg*")),
                "missing RAM data-path false path for {fifo} in:\n{xdc}"
            );
            assert!(
                xdc.contains(&format!("*{fifo}*ram*read_data_reg*")),
                "missing RAM read_data_reg false path for {fifo} in:\n{xdc}"
            );
        }
    }
}
