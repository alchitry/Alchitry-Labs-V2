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

/// Resolves a Lucid signal name (such as `"ctr.q"`, `"led"`, or `"sig_a"`) within
/// a specific module using `NameMap`.
fn resolve_sv_signal_in_module(name_map: &NameMap, sv_module: &str, lucid_sig: &str) -> String {
    if let Some(m) = name_map.modules.iter().find(|m| m.sv_module == sv_module) {
        if let Some(s) = m.signals.iter().find(|s| s.lucid_name == lucid_sig) {
            return s.sv_name.clone();
        }
        // Also support referencing a DFF by base name (auto-append `.q`)
        let with_q = format!("{lucid_sig}.q");
        if let Some(s) = m.signals.iter().find(|s| s.lucid_name == with_q) {
            return s.sv_name.clone();
        }
    }
    // Fallback to standard Lucid-to-SV naming convention
    if let Some((dff, field)) = lucid_sig.split_once('.') {
        if field == "q" {
            return format!("D_{dff}_q");
        }
        if field == "d" {
            return format!("D_{dff}_d");
        }
    }
    crate::sv_signal_name(lucid_sig)
}

/// Finds the SV module type of child instance `inst_name` inside `parent_sv`.
fn find_child_module_type(parent_sv: &str, inst_name: &str) -> Option<String> {
    let lines: Vec<&str> = parent_sv.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        // Matches either `child_mod inst_name (` or `) inst_name (`
        let pattern = format!(" {inst_name} (");
        if let Some(before) = trimmed.strip_suffix(&pattern) {
            let before = before.trim();
            if before == ")" {
                // Parameterized instantiation: scan upward for `mod_name #(`
                for prev in lines[..idx].iter().rev() {
                    let pt = prev.trim();
                    if let Some(mod_part) = pt.strip_suffix("#(") {
                        let mod_name = mod_part.trim();
                        if !mod_name.is_empty() {
                            return Some(mod_name.to_owned());
                        }
                    }
                }
            } else if let Some(mod_name) = before.split_whitespace().last() {
                return Some(mod_name.to_owned());
            }
        }
    }
    None
}

/// Injects an `output logic [width-1:0] __alchitry_dbg_tap` port and `assign` into `sv`.
fn inject_tap_port_and_assign(sv: &str, width: u32, concat_expr: &str) -> Result<String, String> {
    // Insert port before the closing `);` of the module header
    let header_end = sv
        .find(");")
        .ok_or_else(|| "could not find module port list closing `);`".to_owned())?;
    let port_decl = format!(",\n    output logic [{width}-1:0] __alchitry_dbg_tap\n");
    let mut out = String::with_capacity(sv.len() + port_decl.len() + concat_expr.len() + 64);
    out.push_str(&sv[..header_end]);
    out.push_str(&port_decl);
    out.push_str(&sv[header_end..]);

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
    let marker = format!(" {inst_name} (");
    let inst_pos = parent_sv
        .find(&marker)
        .ok_or_else(|| format!("could not find instance `{inst_name}` in parent SV"))?;
    let rest = &parent_sv[inst_pos..];
    let close_rel = rest
        .find(");")
        .ok_or_else(|| format!("could not find closing `);` for instance `{inst_name}`"))?;
    let close_abs = inst_pos + close_rel;

    let mut out = String::with_capacity(parent_sv.len() + 128);
    // Declare wire right before the first `always` or before `inst_pos`
    let header_end = parent_sv
        .find(");")
        .ok_or_else(|| "could not find parent module header closing `);`".to_owned())?;
    let decl_pos = header_end + 2;
    let wire_decl = format!("\n    logic [{width}-1:0] {wire_name};\n");
    let conn = format!(",\n        .__alchitry_dbg_tap({wire_name})\n    ");

    out.push_str(&parent_sv[..decl_pos]);
    out.push_str(&wire_decl);
    out.push_str(&parent_sv[decl_pos..close_abs]);
    out.push_str(&conn);
    out.push_str(&parent_sv[close_abs..]);
    Ok(out)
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

    let total_width: u32 = spec.signals.iter().map(|s| s.width).sum();
    if total_width == 0 {
        return Err("total tapped probe width must be > 0".to_owned());
    }
    let probe_width = match spec.profile {
        InstrumentProfile::Balanced => total_width.max(2).next_power_of_two(),
        InstrumentProfile::Full => total_width.max(2),
        InstrumentProfile::Simple => total_width,
    };
    let capture_width = match spec.profile {
        InstrumentProfile::Full => spec.capture_width.unwrap_or(probe_width).min(probe_width),
        _ => probe_width,
    };

    let top_file_idx = translation
        .files
        .iter()
        .position(|f| {
            f.name == format!("{}.sv", spec.top_module)
                || f.text.contains(&format!("module {} ", spec.top_module))
                || f.text.contains(&format!("module {}(", spec.top_module))
        })
        .ok_or_else(|| format!("top module `{}` not found in translation", spec.top_module))?;

    // Separate top-level signals vs single-hop nested instance signals (`inst.sig` where `inst` is a child module)
    let mut top_concat_terms: Vec<String> = Vec::new();
    let mut child_taps: BTreeMap<String, Vec<(String, u32)>> = BTreeMap::new();

    for sig in &spec.signals {
        // Distinguish `dff.q` (top-level DFF) from `child_inst.sig`
        let is_top_dff = sig
            .lucid_path
            .split_once('.')
            .is_some_and(|(_, rest)| rest == "q" || rest == "d");
        if !is_top_dff
            && let Some((inst, inner)) = sig.lucid_path.split_once('.')
            && find_child_module_type(&translation.files[top_file_idx].text, inst).is_some()
        {
            let entry = child_taps.entry(inst.to_owned()).or_default();
            entry.push((inner.to_owned(), sig.width));
            continue;
        }
        let sv_expr =
            resolve_sv_signal_in_module(&translation.name_map, &spec.top_module, &sig.lucid_path);
        top_concat_terms.push(sv_expr);
    }

    // Bubble each child instance's tapped signals up via `__alchitry_dbg_tap`
    for (inst_name, inner_sigs) in &child_taps {
        let child_mod = find_child_module_type(&translation.files[top_file_idx].text, inst_name)
            .ok_or_else(|| format!("child instance `{inst_name}` not found in top module"))?;
        let child_file_idx = translation
            .files
            .iter()
            .position(|f| {
                f.name == format!("{child_mod}.sv")
                    || f.text.contains(&format!("module {child_mod} "))
            })
            .ok_or_else(|| format!("child SV file for module `{child_mod}` not found"))?;

        let child_width: u32 = inner_sigs.iter().map(|(_, w)| *w).sum();
        // LSB-first ordering matches ManifestSignal lsb offsets (MSB first in SV `{...}`)
        let mut child_terms: Vec<String> = inner_sigs
            .iter()
            .rev()
            .map(|(s, _)| resolve_sv_signal_in_module(&translation.name_map, &child_mod, s))
            .collect();
        let concat_expr = if child_terms.len() == 1 {
            child_terms.remove(0)
        } else {
            format!("{{{}}}", child_terms.join(", "))
        };

        let updated_child = inject_tap_port_and_assign(
            &translation.files[child_file_idx].text,
            child_width,
            &concat_expr,
        )?;
        translation.files[child_file_idx].text = updated_child;

        let wire_name = format!("__alchitry_dbg_tap_{inst_name}");
        let updated_top = connect_child_tap_in_parent(
            &translation.files[top_file_idx].text,
            inst_name,
            &wire_name,
            child_width,
        )?;
        translation.files[top_file_idx].text = updated_top;
        top_concat_terms.push(wire_name);
    }

    // Build top-level probe bus (LSB-first signal order -> MSB-first SV concatenation)
    let mut sv_terms: Vec<String> = top_concat_terms.into_iter().rev().collect();
    if probe_width > total_width {
        let pad = probe_width - total_width;
        sv_terms.insert(0, format!("{pad}'d0"));
    }
    let bus_expr = format!("{{{}}}", sv_terms.join(", "));

    let clk_sv =
        resolve_sv_signal_in_module(&translation.name_map, &spec.top_module, &spec.clock_lucid);
    let rst_sv = spec
        .reset_lucid
        .as_deref()
        .map(|r| resolve_sv_signal_in_module(&translation.name_map, &spec.top_module, r))
        .unwrap_or_else(|| "1'b0".to_owned());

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

    let transport_inst = match spec.transport {
        InstrumentTransport::Jtag { chain } => format!(
            "    dbg_transport_jtag #(\n        .JTAG_CHAIN({chain})\n    ) __alchitry_dbg_transport (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n"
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

    let glue = format!(
        "\n    // --- Alchitry In-Chip Hardware Debugger Auto-Instrumentation ---\n    logic [{probe_width}-1:0] __alchitry_dbg_bus;\n    assign __alchitry_dbg_bus = {bus_expr};\n    logic [41:0] __alchitry_dbg_reg_req;\n    logic [32:0] __alchitry_dbg_reg_resp;\n    logic [1:0] __alchitry_dbg_cfg_shift;\n    logic [52:0] __alchitry_dbg_stream_out;\n    logic __alchitry_dbg_stream_ready;\n{core_inst}{transport_inst}"
    );

    let top_sv = &mut translation.files[top_file_idx].text;
    let endmod = top_sv
        .rfind("endmodule")
        .ok_or_else(|| "could not find `endmodule` in top SV".to_owned())?;
    top_sv.insert_str(endmod, &glue);

    let mut required_components = vec![
        "Debug/dbg_defs.luc",
        "Debug/dbg_reg_bank.luc",
        "Debug/dbg_mem_ctrl.luc",
        "Memory/simple_dual_port_ram.v",
    ];
    match spec.profile {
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
    match spec.transport {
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
            required_components.push("Debug/dbg_transport_spi.luc");
        }
        InstrumentTransport::Ft => {
            required_components.push("Debug/dbg_transport_ft.luc");
        }
    }

    Ok(InstrumentedResult {
        probe_width,
        capture_width,
        required_components,
    })
}

/// Generates Vivado XDC timing constraints for the `BSCANE2` JTAG clock domain
/// and `async_fifo` gray-code CDC paths inside `dbg_jtag_tap_bridge`.
pub fn generate_vivado_debugger_xdc(tck_max_mhz: f64) -> String {
    let period_ns = 1000.0 / tck_max_mhz.max(1.0);
    format!(
        "# Alchitry In-Chip Hardware Debugger CDC & JTAG Constraints\n\
         create_clock -name alchitry_dbg_tck -period {period_ns:.3} [get_pins -hier -filter {{NAME =~ *bscan*/TCK}}]\n\
         set_clock_groups -asynchronous -group [get_clocks alchitry_dbg_tck]\n\
         set_false_path -to [get_cells -hier -filter {{NAME =~ *flags_sync0*}}]\n\
         set_max_delay -datapath_only -from [get_cells -hier -filter {{NAME =~ *cmd_fifo*gwsync*}}] -to [get_cells -hier -filter {{NAME =~ *cmd_fifo*rsync*}}] 10.0\n\
         set_max_delay -datapath_only -from [get_cells -hier -filter {{NAME =~ *resp_fifo*gwsync*}}] -to [get_cells -hier -filter {{NAME =~ *resp_fifo*rsync*}}] 10.0\n\
         set_max_delay -datapath_only -from [get_cells -hier -filter {{NAME =~ *cfg_fifo*gwsync*}}] -to [get_cells -hier -filter {{NAME =~ *cfg_fifo*rsync*}}] 10.0\n\
         set_max_delay -datapath_only -from [get_cells -hier -filter {{NAME =~ *stream_fifo*gwsync*}}] -to [get_cells -hier -filter {{NAME =~ *stream_fifo*rsync*}}] 10.0\n"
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
                        }],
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
                        }],
                    },
                ],
            },
            diagnostics: Vec::new(),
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
}
