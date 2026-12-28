use std::{fs, path::PathBuf};

use alchitry_library::ComponentLibrary;
use alchitry_project::Workspace;
use alchitry_sim::{SimOptions, Simulator, TestStatus, Trace, run_sv_bench, stage};
use alchitry_toolchain::{CxxStatus, Toolchain};

fn encode_balanced_cfg_for_test(rules_3bit: &[u8], enable_mask: &[bool]) -> Vec<u8> {
    let w = enable_mask.len();
    let stages = (usize::BITS - (w - 1).leading_zeros()) as usize;
    let mut active: Vec<(usize, usize)> = Vec::new();
    let mut target = 0usize;
    for (idx, &en) in enable_mask.iter().enumerate() {
        if en {
            active.push((idx, idx - target));
            target += 1;
        }
    }
    let mut bits = Vec::new();
    for &code in rules_3bit {
        bits.push((code & 1) != 0);
        bits.push((code & 2) != 0);
        bits.push((code & 4) != 0);
    }
    for s in 0..stages {
        let stride = 1usize << s;
        let mux_count = w - stride;
        let mut stage_sel = vec![false; mux_count];
        for (pos, dist) in &mut active {
            if (*dist & stride) != 0 {
                let dst = *pos - stride;
                stage_sel[dst] = true;
                *pos = dst;
                *dist -= stride;
            }
        }
        bits.extend(stage_sel);
    }
    let total_bytes = bits.len().div_ceil(8);
    let pad = total_bytes * 8 - bits.len();
    let mut out = vec![0u8; total_bytes];
    for (i, &b) in bits.iter().enumerate() {
        if b {
            let pos = pad + i;
            out[pos / 8] |= 1u8 << (pos % 8);
        }
    }
    out
}

fn toolchain() -> Option<Toolchain> {
    match Toolchain::locate() {
        Ok(toolchain) => Some(toolchain),
        Err(error) if std::env::var_os("ALCHITRY_REQUIRE_TOOLCHAIN").is_some() => {
            panic!("required toolchain is missing: {}", error.hint)
        }
        Err(_) => None,
    }
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = workspace_root()
        .join("target")
        .join("debugger-sim-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

const DBG_BALANCED_TOP_LUC: &str = r#"
module dbg_balanced_top (
    input clk,
    input rst,
    input data[16],
    input tck,
    input tdi,
    output tdo,
    input sel,
    input capture,
    input shift,
    input update,
    input jtag_reset
) {
    dbg_core_balanced core (
        #PROBE_WIDTH(16),
        #RAM_DEPTH(32),
        #TAG_WIDTH(8),
        #SCHEMA_HASH_LO(32hBEEF1234),
        #SCHEMA_HASH_HI(32h0000ABCD),
        .clk(clk),
        .rst(rst)
    )

    dbg_jtag_tap_bridge bridge (
        #STREAM_FIFO_DEPTH(32),
        .clk(clk),
        .rst(rst)
    )

    always {
        core.data = data

        bridge.tck = tck
        bridge.tdi = tdi
        tdo = bridge.tdo
        bridge.sel = sel
        bridge.capture = capture
        bridge.shift = shift
        bridge.update = update
        bridge.jtag_reset = jtag_reset

        core.reg_req = bridge.reg_req
        bridge.reg_resp = core.reg_resp
        core.cfg_shift = bridge.cfg_shift
        bridge.stream_out = core.stream_out
        core.stream_ready = bridge.stream_ready
    }
}
"#;

fn build_balanced_tb(cfg_2bit_bytes: &[u8], cfg_1bit_bytes: &[u8]) -> String {
    let fmt_bytes = |bs: &[u8]| -> String {
        bs.iter()
            .map(|b| format!("jtag_shift_byte(8'h{b:02X}, rx);"))
            .collect::<Vec<_>>()
            .join("\n            ")
    };
    let send_2bit = fmt_bytes(cfg_2bit_bytes);
    let send_1bit = fmt_bytes(cfg_1bit_bytes);

    format!(
        r#"`timescale 1ns/1ps

module dbg_balanced_tb;
    logic clk = 1'b0;
    logic rst = 1'b1;
    logic [15:0] data = 16'd0;

    logic tck = 1'b0;
    logic tdi = 1'b0;
    logic tdo;
    logic sel = 1'b0;
    logic capture = 1'b0;
    logic shift = 1'b0;
    logic update = 1'b0;
    logic jtag_reset = 1'b0;

    always #5 clk = ~clk;

    dbg_balanced_top dut (
        .clk(clk), .rst(rst), .data(data),
        .tck(tck), .tdi(tdi), .tdo(tdo),
        .sel(sel), .capture(capture), .shift(shift),
        .update(update), .jtag_reset(jtag_reset)
    );

    logic [15:0] pattern_mode = 16'd0;
    logic [15:0] cyc = 16'd0;
    always @(posedge clk) begin
        if (rst) begin
            cyc <= 16'd0;
            data <= 16'd0;
        end else if (pattern_mode == 16'd1) begin
            // Bit 3 toggles every cycle (cyc[0]); bit 12 toggles every 2 cycles (cyc[1])
            cyc <= cyc + 16'd1;
            data <= ({{3'b0, cyc[1], 8'b0, cyc[0], 3'b0}});
        end else if (pattern_mode == 16'd2) begin
            // Quiet for 2000 cycles on bit 9, then varying PRBS-like toggle so post-trigger words differ
            cyc <= cyc + 16'd1;
            if (cyc < 16'd2000) begin
                data <= 16'h0200; // bit 9 high constantly
            end else begin
                data <= (((cyc[0] ^ cyc[4] ^ cyc[5]) == 1'b1) ? 16'h0200 : 16'h0000);
            end
        end
    end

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

    task automatic dbg_flush_stream();
        logic [7:0] rx;
        integer i;
        begin
            jtag_begin_dr();
            jtag_shift_byte(8'h20, rx);
            for (i = 0; i < 5; i = i + 1) jtag_shift_byte(8'h00, rx);
            jtag_end_dr();
        end
    endtask

    task automatic dbg_write_reg(input logic [7:0] addr, input logic [31:0] val);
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

    task automatic dbg_read_reg(input logic [7:0] addr, output logic [31:0] val);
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
            val = {{b3, b2, b1, b0}};
        end
    endtask

    logic [31:0] stream_words [0:127];
    integer stream_count;

    task automatic dbg_read_burst_frames(input integer num_frames);
        logic [7:0] rx, tmp_byte;
        logic [7:0] frame_buf [0:63];
        logic [14:0] vmask;
        integer f, b, s;
        begin
            jtag_begin_dr();
            jtag_shift_byte(8'hE0, rx);
            for (f = 0; f < num_frames; f = f + 1) begin
                for (b = 0; b < 64; b = b + 1) begin
                    jtag_shift_byte(8'h00, tmp_byte);
                    frame_buf[b] = tmp_byte;
                end
                if (frame_buf[0] !== 8'h5A) $error("Frame %0d missing sync", f);
                vmask = {{frame_buf[62][6:0], frame_buf[61]}};
                for (s = 0; s < 15; s = s + 1) begin
                    if (vmask[s]) begin
                        stream_words[stream_count] = {{
                            frame_buf[1 + s*4 + 3],
                            frame_buf[1 + s*4 + 2],
                            frame_buf[1 + s*4 + 1],
                            frame_buf[1 + s*4 + 0]
                        }};
                        stream_count = stream_count + 1;
                    end
                end
            end
            jtag_end_dr();
        end
    endtask

    logic [7:0] rx;
    logic [31:0] reg_val;
    integer i;
    integer total_rle_words;

    initial begin
        repeat (5) @(posedge clk);
        rst = 1'b0;
        repeat (5) @(posedge clk);

        // Verify Balanced Discovery ROM (profile=2, caps include compactor+pow2+word_rle)
        dbg_read_reg(8'h0C, reg_val);
        if (reg_val !== {{8'h02, 12'd16, 12'd16}}) $error("Balanced GEOMETRY mismatch: 0x%08x", reg_val);

        // -----------------------------------------------------------------
        // Test 1: 2-bit Dynamic Compaction (bits 3 and 12) -> 8x RAM Reuse!
        //         32 BRAM words * 8 samples/word = 256 samples (raw, RLE off)
        // -----------------------------------------------------------------
        jtag_begin_dr();
        jtag_shift_byte(8'hC0, rx);
        {send_2bit}
        jtag_end_dr();
        repeat (160) @(posedge clk);

        // PACK_CFG: k_active = 2, log2_k_pow2 = 1 (2 bits -> 8 samples per 16-bit word)
        dbg_write_reg(8'h1C, 32'h00001002);
        dbg_write_reg(8'h20, 32'd31); // post_trigger_words = 31 (capture full 32 words)
        dbg_write_reg(8'h24, 32'd0);  // decim_div = 0
        pattern_mode = 16'd1;
        dbg_write_reg(8'h18, 32'h00000001); // ARM (raw, RLE=0)
        repeat (300) @(posedge clk);
        pattern_mode = 16'd0;

        dbg_read_reg(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd3) $error("Balanced 2-bit capture did not reach DONE (status=0x%08x)", reg_val);

        stream_count = 0;
        dbg_read_burst_frames(3);
        if (stream_count !== 32) $error("Expected 32 packed words (256 samples), got %0d", stream_count);
        // Every 16-bit word packs 8 consecutive 2-bit samples of {{cyc[1], cyc[0]}}:
        // either 16'hE4E4 (00,01,10,11 repeated) or one of its 4 rotations (0xE4E4, 0x3939, 0x4E4E, 0x9393)!
        for (i = 0; i < 32; i = i + 1) begin
            if (stream_words[i][31] !== 1'b0) $error("Unexpected RLE_LONG with RLE off");
            if ((stream_words[i][15:0] !== 16'hE4E4) &&
                (stream_words[i][15:0] !== 16'h3939) &&
                (stream_words[i][15:0] !== 16'h4E4E) &&
                (stream_words[i][15:0] !== 16'h9393)) begin
                $error("2-bit compacted pattern mismatch at word[%0d]: 0x%04x", i, stream_words[i][15:0]);
            end
        end

        // -----------------------------------------------------------------
        // Test 2: 1-bit Compaction (bit 9) + Word-RLE Coalescing!
        //         2000 idle cycles -> 125 identical 16-bit words of 0xFFFF!
        //         With RLE enabled, collapses into a tiny handful of words!
        // -----------------------------------------------------------------
        dbg_write_reg(8'h18, 32'h00000004); // STOP
        dbg_flush_stream();
        rst = 1'b1;
        repeat (4) @(posedge clk);
        rst = 1'b0;
        repeat (4) @(posedge clk);

        jtag_begin_dr();
        jtag_shift_byte(8'hC0, rx);
        {send_1bit}
        jtag_end_dr();
        repeat (160) @(posedge clk);

        // PACK_CFG: k_active = 1, log2_k_pow2 = 0 (1 bit -> 16 samples per 16-bit word)
        dbg_write_reg(8'h1C, 32'h00000001);
        dbg_write_reg(8'h20, 32'd4); // 4 post-trigger words after trigger
        dbg_write_reg(8'h24, 32'd0);
        // Trigger on bit 9 falling edge (after 2000 quiet high cycles), with RLE enabled!
        pattern_mode = 16'd2;
        dbg_write_reg(8'h18, 32'h00000011); // ARM | RLE_ENABLE
        repeat (2200) @(posedge clk);
        pattern_mode = 16'd0;

        dbg_read_reg(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd3) $error("Balanced 1-bit RLE capture did not reach DONE (status=0x%08x)", reg_val);

        stream_count = 0;
        dbg_read_burst_frames(2);
        // Must have dramatically compressed 2000+ cycles (>125 words) into < 15 transport words!
        if (stream_count < 4 || stream_count > 16) begin
            $error("Expected strong RLE compression (4..16 stream words), got %0d", stream_count);
        end
        total_rle_words = 0;
        for (i = 0; i < stream_count; i = i + 1) begin
            if (stream_words[i][31] == 1'b1) begin
                total_rle_words = total_rle_words + stream_words[i][30:0];
            end else begin
                total_rle_words = total_rle_words + 1 + stream_words[i][30:24];
            end
        end
        // 125+ packed 16-sample words = >2000 cycles reconstructed!
        if (total_rle_words < 100) begin
            $error("Expected >=100 reconstructed words from RLE, got %0d", total_rle_words);
        end

        $display("ALL DEBUGGER BALANCED TESTS PASSED (words=%0d, reconstructed=%0d)", stream_count, total_rle_words);
        $finish;
    end
endmodule
"#
    )
}

#[test]
fn dbg_core_balanced_compaction_pow2_and_rle_pass_simulation() {
    // Test 1 config: enable bits 3 and 12 (2 bits), DontCare trigger (0)
    let mut mask_2bit = vec![false; 16];
    mask_2bit[3] = true;
    mask_2bit[12] = true;
    let rules_2bit = vec![0u8; 16];
    let cfg_2bit = encode_balanced_cfg_for_test(&rules_2bit, &mask_2bit);

    // Test 2 config: enable bit 9 (1 bit), Falling edge trigger (4) on bit 9
    let mut mask_1bit = vec![false; 16];
    mask_1bit[9] = true;
    let mut rules_1bit = vec![0u8; 16];
    rules_1bit[9] = 4;
    let cfg_1bit = encode_balanced_cfg_for_test(&rules_1bit, &mask_1bit);

    let out = temp_dir("dbg_core_balanced");
    let proj_dir = out.join("project");
    let src_dir = proj_dir.join("source");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("dbg_balanced_top.luc"), DBG_BALANCED_TOP_LUC).unwrap();

    let alp_path = proj_dir.join("dbg_balanced.alp");
    let alp_text = serde_json::json!({
        "template": {
            "name": "Debug Balanced Test",
            "description": "Debugger Milestone 2 simulation project",
            "boards": ["Alchitry Au"]
        },
        "project": {
            "type": "V1.3",
            "projectName": "Debug Balanced Test",
            "board": "Alchitry Au",
            "sourceFiles": [
                { "file": { "type": "DiskFile", "path": "source/dbg_balanced_top.luc" }, "top": true },
                { "file": { "type": "Component", "path": "Debug/dbg_defs.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_trigger_basic.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_reg_bank.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_mem_ctrl.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_compactor.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_packer_pow2.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_word_rle.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_rle_coalescer.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_core_balanced.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_jtag_tap_bridge.luc" } },
                { "file": { "type": "Component", "path": "Memory/simple_dual_port_ram.v" } },
                { "file": { "type": "Component", "path": "Memory/async_fifo.luc" } }
            ],
            "constraintFiles": []
        }
    })
    .to_string();
    fs::write(&alp_path, &alp_text).unwrap();

    let mut workspace = Workspace::new();
    workspace.load_project(&alp_path, alp_text, &ComponentLibrary::default());

    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    let tb_path = out.join("dbg_balanced_tb.sv");
    fs::write(&tb_path, build_balanced_tb(&cfg_2bit, &cfg_1bit)).unwrap();

    if let Some(toolchain) = toolchain() {
        let mut simulators = vec![Simulator::Icarus];
        if matches!(toolchain.cxx, CxxStatus::Available { .. }) {
            simulators.push(Simulator::Verilator);
        }
        for sim in simulators {
            let opts = SimOptions {
                out_dir: out.join(format!("{sim:?}")),
                simulator: Some(sim),
                trace: Trace::None,
                jobs: 2,
                ..SimOptions::default()
            };
            let report = run_sv_bench(&staged, &tb_path, &toolchain, &opts);
            assert_eq!(
                report.status,
                TestStatus::Passed,
                "Simulator {sim:?} failed: {:?}\n{}",
                report.message,
                report.output
            );
            assert!(report.output.contains("ALL DEBUGGER BALANCED TESTS PASSED"));
        }
    } else {
        let sv_files = staged.sources.clone();
        if let Ok(iverilog_out) = std::process::Command::new("iverilog")
            .arg("-g2012")
            .arg("-s")
            .arg("dbg_balanced_tb")
            .arg("-o")
            .arg(out.join("dbg_balanced_tb.vvp"))
            .args(&sv_files)
            .arg(&tb_path)
            .output()
        {
            assert!(
                iverilog_out.status.success(),
                "iverilog failed:\n{}\n{}",
                String::from_utf8_lossy(&iverilog_out.stdout),
                String::from_utf8_lossy(&iverilog_out.stderr)
            );
            let vvp_out = std::process::Command::new("vvp")
                .arg(out.join("dbg_balanced_tb.vvp"))
                .output()
                .expect("failed to execute vvp");
            let stdout = String::from_utf8_lossy(&vvp_out.stdout);
            let stderr = String::from_utf8_lossy(&vvp_out.stderr);
            assert!(
                vvp_out.status.success()
                    && !stdout.contains("ERROR")
                    && !stderr.contains("ERROR")
                    && stdout.contains("ALL DEBUGGER BALANCED TESTS PASSED"),
                "iverilog simulation failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }

        if let Ok(verilator_out) = std::process::Command::new("verilator")
            .arg("--binary")
            .arg("--timing")
            .arg("--build-jobs")
            .arg("2")
            .arg("-Wno-WIDTHEXPAND")
            .arg("-Wno-WIDTHTRUNC")
            .arg("-Wno-UNUSEDSIGNAL")
            .arg("-Wno-UNUSEDPARAM")
            .arg("-Wno-BLKSEQ")
            .arg("-Wno-UNOPTFLAT")
            .arg("-Wno-TIMESCALEMOD")
            .arg("-Wno-CASEINCOMPLETE")
            .arg("-Wno-CMPCONST")
            .arg("-Wno-ALWCOMBORDER")
            .arg("--top-module")
            .arg("dbg_balanced_tb")
            .arg("-Mdir")
            .arg(out.join("verilator_obj"))
            .args(&sv_files)
            .arg(&tb_path)
            .output()
        {
            assert!(
                verilator_out.status.success(),
                "verilator build failed:\n{}\n{}",
                String::from_utf8_lossy(&verilator_out.stdout),
                String::from_utf8_lossy(&verilator_out.stderr)
            );
            let sim_out = std::process::Command::new(out.join("verilator_obj/Vdbg_balanced_tb"))
                .output()
                .expect("failed to execute Verilator binary");
            let stdout = String::from_utf8_lossy(&sim_out.stdout);
            let stderr = String::from_utf8_lossy(&sim_out.stderr);
            assert!(
                sim_out.status.success()
                    && !stdout.contains("%Error")
                    && !stderr.contains("%Error")
                    && stdout.contains("ALL DEBUGGER BALANCED TESTS PASSED"),
                "verilator simulation failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
    }

    let _ = fs::remove_dir_all(out);
}
