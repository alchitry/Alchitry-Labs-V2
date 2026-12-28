use std::{fs, path::PathBuf};

use alchitry_library::ComponentLibrary;
use alchitry_project::Workspace;
use alchitry_sim::{SimOptions, Simulator, TestStatus, Trace, run_sv_bench, stage};
use alchitry_toolchain::{CxxStatus, Toolchain};

fn encode_full_cfg_for_test(
    term0: &[u8],
    term1: &[u8],
    qual: &[u8],
    enable_mask: &[bool],
) -> Vec<u8> {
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
    for group in [qual, term1, term0] {
        for &code in group {
            bits.push((code & 1) != 0);
            bits.push((code & 2) != 0);
            bits.push((code & 4) != 0);
        }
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

// Decoupled PROBE_WIDTH = 16 > CAPTURE_WIDTH = 8, Artix-7 36-bit BRAM (32 words = 4 pages of 8 words)
const DBG_FULL_TOP_LUC: &str = r#"
module dbg_full_top (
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
    dbg_core_full core (
        #PROBE_WIDTH(16),
        #CAPTURE_WIDTH(8),
        #RAM_WIDTH(36),
        #RAM_DEPTH(32),
        #PAGE_WORDS(8),
        #SCHEMA_HASH_LO(32hF00DF00D),
        #SCHEMA_HASH_HI(32h00001234),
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

fn build_full_tb(cfg_3bit: &[u8], cfg_paged_rle: &[u8]) -> String {
    let fmt_bytes = |bs: &[u8]| -> String {
        bs.iter()
            .map(|b| format!("jtag_shift_byte(8'h{b:02X}, rx);"))
            .collect::<Vec<_>>()
            .join("\n            ")
    };
    let send_3bit = fmt_bytes(cfg_3bit);
    let send_rle = fmt_bytes(cfg_paged_rle);

    format!(
        r#"`timescale 1ns/1ps

module dbg_full_tb;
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

    dbg_full_top dut (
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
            // 3-bit counter placed on bits 2, 7, 14; bit 15 = storage qualifier (always 1)
            cyc <= cyc + 16'd1;
            data <= {{1'b1, cyc[2], 6'b0, cyc[1], 4'b0, cyc[0], 2'b0}};
        end else if (pattern_mode == 16'd2) begin
            // Long quiet runs interspersed with changes on bits 0..3 + bit 15 high
            cyc <= cyc + 16'd1;
            data <= {{1'b1, 11'b0, cyc[9:6]}};
        end
    end

    task automatic tck_pulse(input logic tdi_val, output logic tdo_val);
        begin
            tdi = tdi_val; #25; tdo_val = tdo; tck = 1'b1; #25; tck = 1'b0;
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

    logic [31:0] stream_words [0:63];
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
    logic [1151:0] all_bits;
    logic [2:0] prev_s, cur_s;
    integer i;

    initial begin
        repeat (5) @(posedge clk);
        rst = 1'b0;
        repeat (5) @(posedge clk);

        // Verify Full Discovery ROM (profile=3, probe=16, capture=8, ram_w=36, depth=32, page=8)
        dbg_read_reg(8'h0C, reg_val);
        if (reg_val !== {{8'h03, 12'd16, 12'd8}}) $error("Full GEOMETRY mismatch: 0x%08x", reg_val);
        dbg_read_reg(8'h10, reg_val);
        if (reg_val !== {{8'd36, 16'd32, 8'd8}}) $error("Full RAM_INFO mismatch: 0x%08x", reg_val);

        // -----------------------------------------------------------------
        // Test 1: Bit-Exact 3-bit Packing (Non-Power-of-2!) across 36-bit BRAM
        //         32 words * 36 bits = 1152 bits = EXACTLY 384 samples (12 per word!)
        //         Gearbox packs 32 * 36 = 1152 bits into EXACTLY 36 x 32-bit words!
        // -----------------------------------------------------------------
        jtag_begin_dr();
        jtag_shift_byte(8'hC0, rx);
        {send_3bit}
        jtag_end_dr();
        repeat (260) @(posedge clk);

        dbg_write_reg(8'h1C, 32'd3);   // k_active = 3 (non-power-of-2!)
        dbg_write_reg(8'h20, 32'd31);  // post_trigger_words = 31 (capture full 32 words)
        dbg_write_reg(8'h24, 32'd0);   // combine=0 (term0), decim=0
        pattern_mode = 16'd1;
        dbg_write_reg(8'h18, 32'h00000021); // ARM | RAW_BYPASS
        repeat (450) @(posedge clk);
        pattern_mode = 16'd0;

        dbg_read_reg(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd3) $error("Full 3-bit raw capture did not reach DONE (status=0x%08x)", reg_val);

        stream_count = 0;
        dbg_read_burst_frames(3);
        if (stream_count !== 36) $error("Expected exactly 36 gearbox words (32*36/32), got %0d", stream_count);

        for (i = 0; i < 36; i = i + 1) begin
            all_bits[i*32 +: 32] = stream_words[i];
        end
        prev_s = all_bits[2:0];
        for (i = 1; i < 384; i = i + 1) begin
            cur_s = all_bits[i*3 +: 3];
            if (cur_s !== (prev_s + 3'd1)) begin
                $error("Bit-exact 3-bit sample[%0d] mismatch: %0d -> %0d", i, prev_s, cur_s);
            end
            prev_s = cur_s;
        end

        // -----------------------------------------------------------------
        // Test 2: Paged Bitstream RLE (4-bit active) + Keyframes at bit 0 of Page 0
        // -----------------------------------------------------------------
        dbg_write_reg(8'h18, 32'h00000004); // STOP
        dbg_flush_stream();
        rst = 1'b1;
        repeat (4) @(posedge clk);
        rst = 1'b0;
        repeat (4) @(posedge clk);

        jtag_begin_dr();
        jtag_shift_byte(8'hC0, rx);
        {send_rle}
        jtag_end_dr();
        repeat (260) @(posedge clk);

        dbg_write_reg(8'h1C, 32'd4);  // k_active = 4
        dbg_write_reg(8'h20, 32'd15); // 16 words = 2 full pages
        dbg_write_reg(8'h24, 32'd0);
        pattern_mode = 16'd2;
        dbg_write_reg(8'h18, 32'h00000011); // ARM | RLE_ENABLE (paged_mode = 1)
        repeat (4500) @(posedge clk);
        pattern_mode = 16'd0;

        dbg_read_reg(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd3) $error("Full paged RLE capture did not reach DONE (status=0x%08x)", reg_val);

        stream_count = 0;
        dbg_read_burst_frames(2);
        // 16 words * 36 bits = 576 bits = 18 x 32-bit gearbox words
        if (stream_count < 16) $error("Expected >=16 gearbox words for paged RLE capture, got %0d", stream_count);
        // Bit 0..4 of Page 0 MUST be the Keyframe prefix 5'b00111 (LSB-first: 1,1,1,0,0)!
        if (stream_words[0][4:0] !== 5'b00111) begin
            $error("Page 0 does not start with Keyframe prefix 5'b00111 (got 5'b%05b)", stream_words[0][4:0]);
        end

        $display("ALL DEBUGGER FULL TESTS PASSED (raw_3bit=384 samples, paged_words=%0d)", stream_count);
        $finish;
    end
endmodule
"#
    )
}

#[test]
fn dbg_core_full_bit_exact_and_paged_rle_pass_simulation() {
    // Test 1: 3 bits enabled (2, 7, 14), qual = bit 15 High (2), term0 = DontCare
    let mut mask_3bit = vec![false; 16];
    mask_3bit[2] = true;
    mask_3bit[7] = true;
    mask_3bit[14] = true;
    let term0 = vec![0u8; 16];
    let term1 = vec![0u8; 16];
    let mut qual = vec![0u8; 16];
    qual[15] = 2; // TRIG_HIGH on bit 15
    let cfg_3bit = encode_full_cfg_for_test(&term0, &term1, &qual, &mask_3bit);

    // Test 2: 4 bits enabled (0..3), qual = bit 15 High, term0 = DontCare
    let mut mask_4bit = vec![false; 16];
    for m in mask_4bit.iter_mut().take(4) {
        *m = true;
    }
    let cfg_rle = encode_full_cfg_for_test(&term0, &term1, &qual, &mask_4bit);

    let out = temp_dir("dbg_core_full");
    let proj_dir = out.join("project");
    let src_dir = proj_dir.join("source");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("dbg_full_top.luc"), DBG_FULL_TOP_LUC).unwrap();

    let alp_path = proj_dir.join("dbg_full.alp");
    let alp_text = serde_json::json!({
        "template": {
            "name": "Debug Full Test",
            "description": "Debugger Milestone 3 simulation project",
            "boards": ["Alchitry Au"]
        },
        "project": {
            "type": "V1.3",
            "projectName": "Debug Full Test",
            "board": "Alchitry Au",
            "sourceFiles": [
                { "file": { "type": "DiskFile", "path": "source/dbg_full_top.luc" }, "top": true },
                { "file": { "type": "Component", "path": "Debug/dbg_defs.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_trigger_adv.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_reg_bank.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_mem_ctrl.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_compactor.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_rle_framer.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_bit_packer.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_width_gearbox.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_core_full.luc" } },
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
    let tb_path = out.join("dbg_full_tb.sv");
    fs::write(&tb_path, build_full_tb(&cfg_3bit, &cfg_rle)).unwrap();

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
            assert!(report.output.contains("ALL DEBUGGER FULL TESTS PASSED"));
        }
    } else {
        let sv_files = staged.sources.clone();
        if let Ok(iverilog_out) = std::process::Command::new("iverilog")
            .arg("-g2012")
            .arg("-s")
            .arg("dbg_full_tb")
            .arg("-o")
            .arg(out.join("dbg_full_tb.vvp"))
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
                .arg(out.join("dbg_full_tb.vvp"))
                .output()
                .expect("failed to execute vvp");
            let stdout = String::from_utf8_lossy(&vvp_out.stdout);
            let stderr = String::from_utf8_lossy(&vvp_out.stderr);
            assert!(
                vvp_out.status.success()
                    && !stdout.contains("ERROR")
                    && !stderr.contains("ERROR")
                    && stdout.contains("ALL DEBUGGER FULL TESTS PASSED"),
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
            .arg("-Wno-LATCH")
            .arg("--top-module")
            .arg("dbg_full_tb")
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
            let sim_out = std::process::Command::new(out.join("verilator_obj/Vdbg_full_tb"))
                .output()
                .expect("failed to execute Verilator binary");
            let stdout = String::from_utf8_lossy(&sim_out.stdout);
            let stderr = String::from_utf8_lossy(&sim_out.stderr);
            assert!(
                sim_out.status.success()
                    && !stdout.contains("%Error")
                    && !stderr.contains("%Error")
                    && stdout.contains("ALL DEBUGGER FULL TESTS PASSED"),
                "verilator simulation failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
    }

    let _ = fs::remove_dir_all(out);
}
