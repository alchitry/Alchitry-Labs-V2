use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use alchitry_library::ComponentLibrary;
use alchitry_project::{DebugRleMode, DebuggerGeometry, FlexibleBufferMode, Workspace};
use alchitry_sim::{StagedDesign, stage};
use lucid_sv::debug_instrument::{
    InstrumentFlexBuffer, InstrumentRleMode, InstrumentTransport, required_debugger_components,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SimTransport {
    Direct,
    Jtag,
    Spi,
}

/// Byte-aligned LSB-first packer matching `alchitry_interface::debugger::protocol::pack_byte_aligned_bits`.
pub(crate) fn pack_byte_aligned_bits(bits: &[bool]) -> Vec<u8> {
    if bits.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0u8; bits.len().div_ceil(8)];
    for (i, &bit) in bits.iter().enumerate() {
        if bit {
            out[i / 8] |= 1u8 << (i % 8);
        }
    }
    out
}

/// Encodes per-bit 3-bit trigger rules for byte-wide `dbg_trigger_basic`.
pub(crate) fn encode_basic_trigger_bytes(rules_3bit: &[u8]) -> Vec<u8> {
    let mut bits = Vec::with_capacity(rules_3bit.len() * 3);
    for &code in rules_3bit {
        bits.push((code & 1) != 0);
        bits.push((code & 2) != 0);
        bits.push((code & 4) != 0);
    }
    pack_byte_aligned_bits(&bits)
}

/// Encodes byte-aligned daisy-chained config bytes (`[trigger_bytes..., compactor_bytes...]`)
/// for `host -> dbg_compactor -> dbg_trigger_basic`.
pub(crate) fn encode_compactor_cfg_bytes(rules_3bit: &[u8], enable_mask: &[bool]) -> Vec<u8> {
    let w = enable_mask.len();
    assert!(rules_3bit.len() <= w);
    let stages = if w <= 1 {
        0
    } else {
        (usize::BITS - (w - 1).leading_zeros()) as usize
    };
    let mut active: Vec<(usize, usize)> = Vec::new();
    let mut target = 0usize;
    for (idx, &en) in enable_mask.iter().enumerate() {
        if en {
            active.push((idx, idx - target));
            target += 1;
        }
    }

    let mut comp_bits = Vec::new();
    for s in 0..stages {
        let stride = 1usize << s;
        let mux_count = w.saturating_sub(stride);
        let mut stage_sel = vec![false; mux_count];
        for (pos, dist) in &mut active {
            if (*dist & stride) != 0 {
                let dst = *pos - stride;
                stage_sel[dst] = true;
                *pos = dst;
                *dist -= stride;
            }
        }
        comp_bits.extend(stage_sel);
    }

    let mut out = encode_basic_trigger_bytes(rules_3bit);
    out.extend_from_slice(&pack_byte_aligned_bits(&comp_bits));
    out
}

/// Generates a Lucid module wiring ONLY the composable v2 debugger stages for `geom`,
/// exposing the transport-agnostic `DbgDefs` core bus (`reg_req`, `reg_resp`, `cfg_shift`,
/// `stream_out`, `stream_ready`).
pub(crate) fn generate_composable_core_luc(
    module_name: &str,
    geom: &DebuggerGeometry,
    schema_lo: u32,
    schema_hi: u32,
) -> String {
    generate_composable_core_luc_with_trig_expr(module_name, geom, schema_lo, schema_hi, None)
}

/// Variant of [`generate_composable_core_luc`] allowing an explicit Lucid expression for
/// `trig.trig_data_in` when testing non-contiguous per-signal trigger subsets.
pub(crate) fn generate_composable_core_luc_with_trig_expr(
    module_name: &str,
    geom: &DebuggerGeometry,
    schema_lo: u32,
    schema_hi: u32,
    trig_data_expr: Option<&str>,
) -> String {
    let pw = geom.probe_width;
    let cw = geom.capture_width;
    let tw = geom.trigger_width;
    let rw = geom.ram_width;
    let rd = geom.ram_depth;
    let page_words = geom.page_words;
    let tag_width = geom.tag_width;
    let caps = geom.capabilities;
    let has_flex = u32::from(geom.has_flex_buffer());
    let en_stream = u32::from(geom.has_streaming());
    let en_decim = u32::from(geom.has_decimation());
    let en_holdoff = u32::from(geom.has_holdoff());
    let uses_word_rle = geom.uses_word_rle();
    let uses_delta_rle = geom.uses_delta_rle();
    let uses_byte_packer = geom.uses_byte_packer();
    let hysteresis = if page_words > 0 && page_words < rd {
        page_words
    } else {
        4
    };

    let mut out = String::with_capacity(4096);
    writeln!(
        out,
        "module {module_name} (\n\
         \x20   input clk,\n\
         \x20   input rst,\n\
         \x20   input data[{pw}],\n\
         \x20   input reg_req<DbgDefs.reg_req>,\n\
         \x20   output reg_resp<DbgDefs.reg_resp>,\n\
         \x20   input cfg_shift<DbgDefs.cfg_shift>,\n\
         \x20   output stream_out<DbgDefs.stream_out>,\n\
         \x20   input stream_ready\n\
         ) {{"
    )
    .unwrap();

    writeln!(
        out,
        "    dbg_reg_bank regs (\n\
         \x20       #PROBE_WIDTH({pw}),\n\
         \x20       #CAPTURE_WIDTH({cw}),\n\
         \x20       #TRIGGER_WIDTH({tw}),\n\
         \x20       #RAM_WIDTH({rw}),\n\
         \x20       #RAM_DEPTH({rd}),\n\
         \x20       #PAGE_WORDS({page_words}),\n\
         \x20       #SCHEMA_HASH_LO(32h{schema_lo:08X}),\n\
         \x20       #SCHEMA_HASH_HI(32h{schema_hi:08X}),\n\
         \x20       #CAPS(32h{caps:08X}),\n\
         \x20       #HAS_FLEX({has_flex}),\n\
         \x20       #ENABLE_STREAMING({en_stream}),\n\
         \x20       #ENABLE_DECIMATION({en_decim}),\n\
         \x20       #ENABLE_HOLDOFF({en_holdoff}),\n\
         \x20       .clk(clk),\n\
         \x20       .rst(rst)\n\
         \x20   )"
    )
    .unwrap();

    if tw > 0 {
        writeln!(
            out,
            "\n    dbg_trigger_basic trig (\n\
             \x20       #WIDTH({pw}),\n\
             \x20       #TRIG_WIDTH({tw}),\n\
             \x20       #ENABLE_HOLDOFF({en_holdoff}),\n\
             \x20       .clk(clk),\n\
             \x20       .rst(rst)\n\
             \x20   )"
        )
        .unwrap();
    }

    match geom.flex_buffer {
        FlexibleBufferMode::None => {}
        FlexibleBufferMode::PowerOfTwo => {
            writeln!(
                out,
                "    dbg_compactor comp (#IN_WIDTH({pw}), #OUT_WIDTH({cw}), .clk(clk), .rst(rst))\n\
                 \x20   dbg_packer_pow2 pow2 (#WIDTH({cw}), .clk(clk), .rst(rst))"
            )
            .unwrap();
        }
        FlexibleBufferMode::ByteExact => {
            writeln!(
                out,
                "    dbg_compactor comp (#IN_WIDTH({pw}), #OUT_WIDTH({cw}), .clk(clk), .rst(rst))\n\
                 \x20   dbg_sub_byte_packer sub_byte (#WIDTH({cw}), .clk(clk), .rst(rst))"
            )
            .unwrap();
        }
    }

    if uses_word_rle {
        writeln!(
            out,
            "    dbg_word_rle wrle (#DATA_WIDTH({cw}), #TAG_WIDTH({tag_width}), .clk(clk), .rst(rst))\n\
             \x20   dbg_mem_ctrl mem (#RAM_WIDTH({rw}), #RAM_DEPTH({rd}), #HYSTERESIS({hysteresis}), #USE_RAW_ENTRY(1), #ENABLE_STREAMING({en_stream}), .clk(clk), .rst(rst))\n\
             \x20   dbg_rle_coalescer coal (#DATA_WIDTH({cw}), #TAG_WIDTH({tag_width}), .clk(clk), .rst(rst))"
        )
        .unwrap();
    } else if uses_delta_rle {
        let num_bytes = cw.div_ceil(8);
        let ram_bytes = rw / 8;
        let max_tok_bytes = (num_bytes + 2).max(4);
        let enable_delta = u32::from(geom.enable_delta());
        writeln!(
            out,
            "    dbg_delta_rle drle (#CAPTURE_WIDTH({cw}), #ENABLE_DELTA({enable_delta}), .clk(clk), .rst(rst))\n\
             \x20   dbg_byte_packer bp (#RAM_BYTES({ram_bytes}), #NUM_BYTES({num_bytes}), #MAX_TOK_BYTES({max_tok_bytes}), #PAGED(1), #PAGE_WORDS({page_words}), .clk(clk), .rst(rst))\n\
             \x20   dbg_mem_ctrl mem (#RAM_WIDTH({rw}), #RAM_DEPTH({rd}), #HYSTERESIS({hysteresis}), #USE_RAW_ENTRY(0), #ENABLE_STREAMING({en_stream}), .clk(clk), .rst(rst))"
        )
        .unwrap();
    } else if uses_byte_packer {
        let num_bytes = cw.div_ceil(8);
        let sample_w = num_bytes * 8;
        let ram_bytes = rw / 8;
        writeln!(
            out,
            "    dbg_byte_packer bp (#RAM_BYTES({ram_bytes}), #NUM_BYTES({num_bytes}), #MAX_TOK_BYTES({num_bytes}), #PAGED(0), #PAGE_WORDS(8), .clk(clk), .rst(rst))\n\
             \x20   dbg_mem_ctrl mem (#RAM_WIDTH({rw}), #RAM_DEPTH({rd}), #HYSTERESIS({hysteresis}), #USE_RAW_ENTRY(0), #ENABLE_STREAMING({en_stream}), .clk(clk), .rst(rst))\n\
             \x20   sig eff_k_clamped[8]\n\
             \x20   sig raw_tok[{sample_w}]"
        )
        .unwrap();
    } else {
        writeln!(
            out,
            "    dbg_mem_ctrl mem (#RAM_WIDTH({rw}), #RAM_DEPTH({rd}), #HYSTERESIS({hysteresis}), #USE_RAW_ENTRY(0), #ENABLE_STREAMING({en_stream}), .clk(clk), .rst(rst))"
        )
        .unwrap();
    }

    writeln!(out, "\n    always {{").unwrap();
    writeln!(
        out,
        "        regs.req = reg_req\n\
         \x20       reg_resp = regs.resp\n\
         \x20       regs.fsm_state = mem.fsm_state\n\
         \x20       regs.wrapped = mem.wrapped\n\
         \x20       regs.overflow_seen = mem.overflow_seen\n\
         \x20       regs.has_data = {has_data}\n\
         \x20       regs.wptr = mem.wptr_out\n\
         \x20       regs.sample_cnt_lo = mem.sample_cnt_lo\n\
         \x20       regs.sample_cnt_hi = mem.sample_cnt_hi\n\
         \x20       regs.trig_pos_lo = mem.trig_pos_lo\n\
         \x20       regs.dropped_total = mem.dropped_total\n\
         \x20       regs.gap_info = mem.gap_info\n\
         \x20       regs.gap_delta = mem.gap_delta\n\
         \x20       regs.gap_len = mem.gap_len",
        has_data = if uses_word_rle {
            "coal.has_data"
        } else {
            "mem.has_data"
        }
    )
    .unwrap();

    let (trig_valid_expr, trig_data_out_expr, trig_fire_expr) = if tw > 0 {
        let trig_cfg_in = match geom.flex_buffer {
            FlexibleBufferMode::None => "cfg_shift.data",
            FlexibleBufferMode::PowerOfTwo | FlexibleBufferMode::ByteExact => "comp.cfg_shift_out",
        };
        let default_trig_in = if tw == pw {
            "data".to_owned()
        } else {
            format!("data[{tw} - 1:0]")
        };
        let trig_in = trig_data_expr.unwrap_or(&default_trig_in);
        writeln!(
            out,
            "\n        trig.data_in = data\n\
             \x20       trig.trig_data_in = {trig_in}\n\
             \x20       trig.armed = (mem.fsm_state == DbgDefs.STATE_ARMED) && !regs.clear_pulse\n\
             \x20       trig.sample_ce = regs.sample_ce\n\
             \x20       trig.holdoff = regs.holdoff_count\n\
             \x20       trig.cfg_shift_en = cfg_shift.en\n\
             \x20       trig.cfg_shift_in = {trig_cfg_in}"
        )
        .unwrap();
        ("trig.valid_out", "trig.data_out", "trig.triggered")
    } else {
        ("regs.sample_ce", "data", "1b0")
    };

    let gated_valid = format!("({trig_valid_expr} && mem.sample_accept)");
    let (stage_valid, stage_data, stage_trig) = match geom.flex_buffer {
        FlexibleBufferMode::None => (gated_valid.as_str(), trig_data_out_expr, trig_fire_expr),
        FlexibleBufferMode::PowerOfTwo => {
            writeln!(
                out,
                "\n        comp.clear = regs.clear_pulse\n\
                 \x20       comp.valid_in = {trig_valid_expr} && mem.sample_accept\n\
                 \x20       comp.data_in = {trig_data_out_expr}\n\
                 \x20       comp.trig_in = {trig_fire_expr}\n\
                 \x20       comp.k_active = regs.eff_k\n\
                 \x20       comp.cfg_shift_en = cfg_shift.en\n\
                 \x20       comp.cfg_shift_in = cfg_shift.data\n\
                 \n\
                 \x20       pow2.clear = regs.clear_pulse\n\
                 \x20       pow2.sample_valid = comp.valid_out\n\
                 \x20       pow2.sample_data = comp.data_out\n\
                 \x20       pow2.sample_trig = comp.trig_out\n\
                 \x20       pow2.log2_k = regs.eff_log2_k"
            )
            .unwrap();
            ("pow2.word_valid", "pow2.word_data", "pow2.word_trig")
        }
        FlexibleBufferMode::ByteExact => {
            writeln!(
                out,
                "\n        comp.clear = regs.clear_pulse\n\
                 \x20       comp.valid_in = {trig_valid_expr} && mem.sample_accept\n\
                 \x20       comp.data_in = {trig_data_out_expr}\n\
                 \x20       comp.trig_in = {trig_fire_expr}\n\
                 \x20       comp.k_active = regs.eff_k\n\
                 \x20       comp.cfg_shift_en = cfg_shift.en\n\
                 \x20       comp.cfg_shift_in = cfg_shift.data\n\
                 \n\
                 \x20       sub_byte.clear = regs.clear_pulse\n\
                 \x20       sub_byte.sample_valid = comp.valid_out\n\
                 \x20       sub_byte.sample_data = comp.data_out\n\
                 \x20       sub_byte.sample_trig = comp.trig_out\n\
                 \x20       sub_byte.k_active = regs.eff_k"
            )
            .unwrap();
            (
                "sub_byte.word_valid",
                "sub_byte.word_data",
                "sub_byte.word_trig",
            )
        }
    };

    let (wr_valid, wr_data, wr_trig) = if uses_word_rle {
        writeln!(
            out,
            "\n        wrle.clear = regs.clear_pulse\n\
             \x20       wrle.rle_enable = regs.rle_enable\n\
             \x20       wrle.streaming = (mem.fsm_state == DbgDefs.STATE_STREAMING)\n\
             \x20       wrle.in_valid = {stage_valid}\n\
             \x20       wrle.in_data = {stage_data}\n\
             \x20       wrle.in_trig = {stage_trig}"
        )
        .unwrap();
        ("wrle.out_valid", "wrle.out_word", "wrle.out_trig")
    } else if uses_delta_rle {
        let delta_k = if matches!(geom.flex_buffer, FlexibleBufferMode::ByteExact) {
            "regs.eff_k".to_owned()
        } else {
            format!("12d{cw}")
        };
        writeln!(
            out,
            "\n        drle.clear = regs.clear_pulse\n\
             \x20       drle.rle_enable = regs.rle_enable\n\
             \x20       drle.streaming = (mem.fsm_state == DbgDefs.STATE_STREAMING)\n\
             \x20       drle.post_trigger = (mem.fsm_state == DbgDefs.STATE_POST_TRIGGER)\n\
             \x20       drle.k_active = {delta_k}\n\
             \x20       drle.sample_valid = {stage_valid}\n\
             \x20       drle.sample_data = {stage_data}\n\
             \x20       drle.sample_trig = {stage_trig}\n\
             \n\
             \x20       bp.clear = regs.clear_pulse\n\
             \x20       bp.armed = (mem.fsm_state == DbgDefs.STATE_ARMED) && !regs.clear_pulse\n\
             \x20       bp.flush_now = drle.hb_tick\n\
             \x20       bp.active_bytes = drle.active_bytes\n\
             \x20       bp.tok_valid = drle.tok_valid\n\
             \x20       bp.tok_is_rle = drle.tok_is_rle\n\
             \x20       bp.tok_bytes = drle.tok_bytes\n\
             \x20       bp.tok_len = drle.tok_len\n\
             \x20       bp.tok_trig = drle.tok_trig\n\
             \x20       bp.tok_sample = drle.tok_sample"
        )
        .unwrap();
        ("bp.word_valid", "bp.word_data", "bp.word_trig")
    } else if uses_byte_packer {
        writeln!(
            out,
            "\n        eff_k_clamped = (regs.eff_k == 12d0 || regs.eff_k > 12d{cw}) ? 8d{cw} : regs.eff_k[7:0]\n\
             \x20       raw_tok = 0\n\
             \x20       raw_tok[{cw} - 1:0] = {stage_data}\n\
             \x20       bp.clear = regs.clear_pulse\n\
             \x20       bp.armed = 0\n\
             \x20       bp.flush_now = 0\n\
             \x20       bp.active_bytes = $resize((eff_k_clamped + 8d7) >> 3, 5)\n\
             \x20       bp.tok_valid = {stage_valid}\n\
             \x20       bp.tok_is_rle = 0\n\
             \x20       bp.tok_bytes = raw_tok\n\
             \x20       bp.tok_len = 5d0\n\
             \x20       bp.tok_trig = {stage_trig}\n\
             \x20       bp.tok_sample = 0"
        )
        .unwrap();
        ("bp.word_valid", "bp.word_data", "bp.word_trig")
    } else {
        (stage_valid, stage_data, stage_trig)
    };

    writeln!(
        out,
        "\n        mem.arm_pulse = regs.arm_pulse\n\
         \x20       mem.force_pulse = regs.force_pulse\n\
         \x20       mem.stop_pulse = regs.stop_pulse\n\
         \x20       mem.stream_mode = regs.stream_mode\n\
         \x20       mem.post_trigger_words = regs.post_trigger_words\n\
         \x20       mem.wr_valid = {wr_valid}\n\
         \x20       mem.wr_data = {wr_data}\n\
         \x20       mem.trigger_fire = {wr_trig}\n\
         \x20       mem.sample_in_valid = {trig_valid_expr}\n\
         \x20       mem.gap_pop = regs.gap_pop"
    )
    .unwrap();

    if uses_word_rle {
        writeln!(
            out,
            "        mem.stream_ready = 0\n\
             \x20       mem.raw_entry_ready = coal.entry_ready\n\
             \n\
             \x20       coal.clear = regs.clear_pulse\n\
             \x20       coal.mem_done = (mem.fsm_state == DbgDefs.STATE_DONE)\n\
             \x20       coal.streaming = (mem.fsm_state == DbgDefs.STATE_STREAMING)\n\
             \x20       coal.mem_has_data = mem.has_data\n\
             \x20       coal.rle_valid = wrle.out_valid\n\
             \x20       coal.hb_tick = wrle.hb_tick\n\
             \x20       coal.entry_valid = mem.raw_entry_valid\n\
             \x20       coal.entry_data = mem.raw_entry_data\n\
             \x20       coal.flags_in = c{{mem.overflow_seen, mem.fsm_state}}\n\
             \x20       stream_out = coal.stream_out\n\
             \x20       coal.stream_ready = stream_ready"
        )
        .unwrap();
    } else {
        writeln!(
            out,
            "        mem.raw_entry_ready = 0\n\
             \x20       stream_out = mem.stream_out\n\
             \x20       mem.stream_ready = stream_ready"
        )
        .unwrap();
    }

    writeln!(out, "    }}\n}}").unwrap();
    out
}

fn to_instr_flex(flex: FlexibleBufferMode) -> InstrumentFlexBuffer {
    match flex {
        FlexibleBufferMode::None => InstrumentFlexBuffer::None,
        FlexibleBufferMode::PowerOfTwo => InstrumentFlexBuffer::PowerOfTwo,
        FlexibleBufferMode::ByteExact => InstrumentFlexBuffer::ByteExact,
    }
}

fn to_instr_rle(rle: DebugRleMode) -> InstrumentRleMode {
    match rle {
        DebugRleMode::Off => InstrumentRleMode::Off,
        DebugRleMode::Word => InstrumentRleMode::Word,
        DebugRleMode::Byte => InstrumentRleMode::Byte,
    }
}

/// Collects the deduplicated library component list for one or more `(flex, rle, transport)` configs
/// using the production `required_debugger_components` resolver (filtering out `Primitives/bscane2.v`
/// and `dbg_transport_jtag.luc` when simulating `dbg_jtag_tap_bridge` directly without Xilinx BSCAN).
pub(crate) fn collect_sim_components(
    configs: &[(FlexibleBufferMode, DebugRleMode, SimTransport)],
) -> Vec<&'static str> {
    let mut comps: Vec<&'static str> = Vec::new();
    for &(flex, rle, transport) in configs {
        let instr_t = match transport {
            SimTransport::Direct => InstrumentTransport::Ft,
            SimTransport::Jtag => InstrumentTransport::Jtag { chain: 2 },
            SimTransport::Spi => InstrumentTransport::Spi,
        };
        for comp in
            required_debugger_components(to_instr_flex(flex), to_instr_rle(rle), instr_t, true)
        {
            if matches!(
                comp,
                "Primitives/bscane2.v" | "Debug/dbg_transport_jtag.luc"
            ) {
                continue;
            }
            if !comps.contains(&comp) {
                comps.push(comp);
            }
        }
    }
    comps
}

/// Stages a synthetic Lucid project with the provided disk source files and library components.
pub(crate) fn stage_debugger_project(
    out: &Path,
    top_file: &str,
    disk_files: &[(&str, &str)],
    components: &[&str],
) -> StagedDesign {
    let proj_dir = out.join("project");
    let src_dir = proj_dir.join("source");
    fs::create_dir_all(&src_dir).unwrap();

    let mut source_entries = Vec::new();
    for &(rel_path, contents) in disk_files {
        let full_path = proj_dir.join(rel_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&full_path, contents).unwrap();
        if rel_path == top_file {
            source_entries.push(serde_json::json!({
                "file": { "type": "DiskFile", "path": rel_path },
                "top": true
            }));
        } else {
            source_entries.push(serde_json::json!({
                "file": { "type": "DiskFile", "path": rel_path }
            }));
        }
    }
    for &comp in components {
        source_entries.push(serde_json::json!({
            "file": { "type": "Component", "path": comp }
        }));
    }

    let alp_path = proj_dir.join("dbg_sim.alp");
    let alp_text = serde_json::json!({
        "template": {
            "name": "Debug v2 Sim",
            "description": "Composable v2 debugger RTL simulation",
            "boards": ["Alchitry Au"]
        },
        "project": {
            "type": "V1.3",
            "projectName": "Debug v2 Sim",
            "board": "Alchitry Au",
            "sourceFiles": source_entries,
            "constraintFiles": []
        }
    })
    .to_string();
    fs::write(&alp_path, &alp_text).unwrap();

    let mut workspace = Workspace::new();
    workspace.load_project(&alp_path, alp_text, &ComponentLibrary::default());
    match stage(&mut workspace, out.join("staged")) {
        Ok(staged) => staged,
        Err(err) => {
            let diags = workspace.diagnostics();
            panic!("stage_debugger_project failed: {err:?}\ndiagnostics:\n{diags:#?}");
        }
    }
}

/// Reusable SystemVerilog JTAG TAP bit-banging and Protocol v2 transaction tasks.
pub(crate) const JTAG_TASKS_SV: &str = r#"
    task automatic tck_pulse(input logic tdi_val, output logic tdo_val);
        begin
            tdi = tdi_val;
            #25;
            tdo_val = tdo;
            tck = 1'b1;
            #25;
            tck = 1'b0;
        end
    endtask

    task automatic jtag_begin_dr();
        logic dummy;
        begin
            sel = 1'b1; capture = 1'b1; shift = 1'b0; update = 1'b0;
            tck_pulse(1'b0, dummy);
            capture = 1'b0; shift = 1'b1;
        end
    endtask

    task automatic jtag_end_dr();
        logic dummy;
        begin
            shift = 1'b0; update = 1'b1;
            tck_pulse(1'b0, dummy);
            update = 1'b0; sel = 1'b0;
        end
    endtask

    task automatic jtag_shift_byte(input logic [7:0] tx, output logic [7:0] rx);
        integer b;
        logic bit_out;
        begin
            rx = 8'h00;
            for (b = 0; b < 8; b = b + 1) begin
                tck_pulse(tx[b], bit_out);
                rx[b] = bit_out;
            end
        end
    endtask

    task automatic jtag_status(output logic [7:0] status_byte);
        begin
            jtag_begin_dr();
            jtag_shift_byte(8'h00, status_byte);
            jtag_end_dr();
        end
    endtask

    task automatic jtag_flush_stream();
        logic [7:0] rx;
        integer i;
        begin
            jtag_begin_dr();
            jtag_shift_byte(8'h20, rx);
            for (i = 0; i < 6; i = i + 1) jtag_shift_byte(8'h00, rx);
            jtag_end_dr();
        end
    endtask

    task automatic jtag_write_reg(input logic [7:0] addr, input logic [31:0] val);
        logic [7:0] rx;
        begin
            jtag_begin_dr();
            jtag_shift_byte(8'h80, rx);
            jtag_shift_byte(addr, rx);
            jtag_shift_byte(val[7:0], rx);
            jtag_shift_byte(val[15:8], rx);
            jtag_shift_byte(val[23:16], rx);
            jtag_shift_byte(val[31:24], rx);
            jtag_end_dr();
        end
    endtask

    task automatic jtag_read_reg(input logic [7:0] addr, output logic [31:0] val);
        logic [7:0] rx, b0, b1, b2, b3;
        begin
            jtag_begin_dr();
            jtag_shift_byte(8'h40, rx);
            jtag_shift_byte(addr, rx);
            jtag_shift_byte(8'h00, rx);
            jtag_shift_byte(8'h00, rx);
            jtag_shift_byte(8'h00, b0);
            jtag_shift_byte(8'h00, b1);
            jtag_shift_byte(8'h00, b2);
            jtag_shift_byte(8'h00, b3);
            jtag_end_dr();
            val = {b3, b2, b1, b0};
        end
    endtask
"#;
