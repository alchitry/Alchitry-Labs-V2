use std::{
    fs,
    path::{Path, PathBuf},
};

use alchitry_library::ComponentLibrary;
use alchitry_project::Workspace;
use alchitry_sim::{SimOptions, Simulator, TestStatus, Trace, run_sv_bench, stage};
use alchitry_toolchain::{CxxStatus, Toolchain};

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

fn run_bench_on_available_simulators(
    out: &Path,
    staged: &alchitry_sim::StagedDesign,
    tb_path: &Path,
    top_tb: &str,
    pass_banner: &str,
) {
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
            let report = run_sv_bench(staged, tb_path, &toolchain, &opts);
            assert_eq!(
                report.status,
                TestStatus::Passed,
                "Simulator {sim:?} failed: {:?}\n{}",
                report.message,
                report.output
            );
            assert!(report.output.contains(pass_banner));
        }
    } else {
        let sv_files = staged.sources.clone();
        if let Ok(iverilog_out) = std::process::Command::new("iverilog")
            .arg("-g2012")
            .arg("-s")
            .arg(top_tb)
            .arg("-o")
            .arg(out.join(format!("{top_tb}.vvp")))
            .args(&sv_files)
            .arg(tb_path)
            .output()
        {
            assert!(
                iverilog_out.status.success(),
                "iverilog compile failed:\n{}\n{}",
                String::from_utf8_lossy(&iverilog_out.stdout),
                String::from_utf8_lossy(&iverilog_out.stderr)
            );
            let vvp_out = std::process::Command::new("vvp")
                .arg(out.join(format!("{top_tb}.vvp")))
                .output()
                .expect("failed to execute vvp");
            let stdout = String::from_utf8_lossy(&vvp_out.stdout);
            let stderr = String::from_utf8_lossy(&vvp_out.stderr);
            assert!(
                vvp_out.status.success()
                    && !stdout.contains("ERROR")
                    && !stderr.contains("ERROR")
                    && stdout.contains(pass_banner),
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
            .arg(top_tb)
            .arg("-Mdir")
            .arg(out.join("verilator_obj"))
            .args(&sv_files)
            .arg(tb_path)
            .output()
        {
            assert!(
                verilator_out.status.success(),
                "verilator build failed:\n{}\n{}",
                String::from_utf8_lossy(&verilator_out.stdout),
                String::from_utf8_lossy(&verilator_out.stderr)
            );
            let sim_out = std::process::Command::new(out.join(format!("verilator_obj/V{top_tb}")))
                .output()
                .expect("failed to execute Verilator binary");
            let stdout = String::from_utf8_lossy(&sim_out.stdout);
            let stderr = String::from_utf8_lossy(&sim_out.stderr);
            assert!(
                sim_out.status.success()
                    && !stdout.contains("%Error")
                    && !stderr.contains("%Error")
                    && stdout.contains(pass_banner),
                "verilator simulation failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
    }
}

const DBG_BALANCED_REGR_TOP_LUC: &str = r#"
module dbg_balanced_regr_top (
    input clk,
    input rst,
    input data2[2],
    input data16[16],

    // Direct bus to 2-bit / TAG_WIDTH=4 balanced core
    input req2_valid,
    input req2_write,
    input req2_addr[8],
    input req2_wdata[32],
    output resp2_valid,
    output resp2_rdata[32],
    output s2_valid,
    output s2_data[32],
    input s2_ready,

    // Direct bus to 16-bit / TAG_WIDTH=16 balanced core
    input req16_valid,
    input req16_write,
    input req16_addr[8],
    input req16_wdata[32],
    output resp16_valid,
    output resp16_rdata[32],
    output s16_valid,
    output s16_data[32],
    input s16_ready,

    // Direct bus to 16-bit / TAG_WIDTH=8 balanced core (marker coalescing test)
    input req8_valid,
    input req8_write,
    input req8_addr[8],
    input req8_wdata[32],
    output s8_valid,
    output s8_data[32],
    input s8_ready
) {
    // Exposes Bug 1.1 (tag_val[6:0] when TAG_WIDTH=4 < 8) AND Bug 1.2 (sel_cfg.q[0:1] when PROBE_WIDTH=2)
    dbg_core_balanced core2 (
        #PROBE_WIDTH(2),
        #RAM_DEPTH(16),
        #TAG_WIDTH(4),
        .clk(clk),
        .rst(rst)
    )

    // Exposes Bug 3.1 (inline RLE run >= 128 truncated to 7 bits when TAG_WIDTH=16)
    dbg_core_balanced core16 (
        #PROBE_WIDTH(16),
        #RAM_DEPTH(16),
        #TAG_WIDTH(16),
        .clk(clk),
        .rst(rst)
    )

    // Exposes Bug 3.2c (consecutive 128-word markers in STATE_DONE fail to coalesce across 1-cycle BRAM bubble)
    dbg_core_balanced core8 (
        #PROBE_WIDTH(16),
        #RAM_DEPTH(16),
        #TAG_WIDTH(8),
        .clk(clk),
        .rst(rst)
    )

    always {
        core2.data = data2
        core2.reg_req.valid = req2_valid
        core2.reg_req.write = req2_write
        core2.reg_req.addr = req2_addr
        core2.reg_req.wdata = req2_wdata
        core2.cfg_shift.en = 0
        core2.cfg_shift.data = 0
        core2.stream_ready = s2_ready
        resp2_valid = core2.reg_resp.valid
        resp2_rdata = core2.reg_resp.rdata
        s2_valid = core2.stream_out.valid
        s2_data = core2.stream_out.data

        core16.data = data16
        core16.reg_req.valid = req16_valid
        core16.reg_req.write = req16_write
        core16.reg_req.addr = req16_addr
        core16.reg_req.wdata = req16_wdata
        core16.cfg_shift.en = 0
        core16.cfg_shift.data = 0
        core16.stream_ready = s16_ready
        resp16_valid = core16.reg_resp.valid
        resp16_rdata = core16.reg_resp.rdata
        s16_valid = core16.stream_out.valid
        s16_data = core16.stream_out.data

        core8.data = data16
        core8.reg_req.valid = req8_valid
        core8.reg_req.write = req8_write
        core8.reg_req.addr = req8_addr
        core8.reg_req.wdata = req8_wdata
        core8.cfg_shift.en = 0
        core8.cfg_shift.data = 0
        core8.stream_ready = s8_ready
        s8_valid = core8.stream_out.valid
        s8_data = core8.stream_out.data
    }
}
"#;

const DBG_BALANCED_REGR_TB_SV: &str = r#"`timescale 1ns/1ps

module dbg_balanced_regr_tb;
    logic clk = 1'b0;
    logic rst = 1'b1;
    logic [1:0] data2 = 2'd0;
    logic [15:0] data16 = 16'hCAFE;

    logic req2_valid = 0, req2_write = 0, s2_ready = 0;
    logic [7:0] req2_addr = 0;
    logic [31:0] req2_wdata = 0, resp2_rdata;
    logic resp2_valid, s2_valid;
    logic [31:0] s2_data;

    logic req16_valid = 0, req16_write = 0, s16_ready = 0;
    logic [7:0] req16_addr = 0;
    logic [31:0] req16_wdata = 0, resp16_rdata;
    logic resp16_valid, s16_valid;
    logic [31:0] s16_data;

    logic req8_valid = 0, req8_write = 0, s8_ready = 0;
    logic [7:0] req8_addr = 0;
    logic [31:0] req8_wdata = 0;
    logic s8_valid;
    logic [31:0] s8_data;

    always #5 clk = ~clk;

    dbg_balanced_regr_top dut (.*);

    task automatic write16(input logic [7:0] addr, input logic [31:0] val);
        begin
            @(negedge clk);
            req16_valid = 1'b1; req16_write = 1'b1; req16_addr = addr; req16_wdata = val;
            @(negedge clk);
            req16_valid = 1'b0; req16_write = 1'b0;
        end
    endtask

    task automatic write8(input logic [7:0] addr, input logic [31:0] val);
        begin
            @(negedge clk);
            req8_valid = 1'b1; req8_write = 1'b1; req8_addr = addr; req8_wdata = val;
            @(negedge clk);
            req8_valid = 1'b0; req8_write = 1'b0;
        end
    endtask

    logic [31:0] out16 [0:31];
    int cnt16 = 0;
    int total_words_16 = 0;

    logic [31:0] out8 [0:31];
    int cnt8 = 0;

    always @(posedge clk) begin
        if (!rst && s16_valid && s16_ready) begin
            out16[cnt16] <= s16_data;
            cnt16 <= cnt16 + 1;
        end
        if (!rst && s8_valid && s8_ready) begin
            out8[cnt8] <= s8_data;
            cnt8 <= cnt8 + 1;
        end
    end

    initial begin
        repeat (5) @(negedge clk);
        rst = 1'b0;
        repeat (5) @(negedge clk);

        // -----------------------------------------------------------------
        // 1. TAG_WIDTH=16 inline RLE >= 128 preservation test:
        //    Capture initial word 0xCAFE (triggers once with default DontCare rules),
        //    followed by >200 more cycles of 0xCAFE, then 1 changed word 0xBEEF -> post_trigger_words = 1!
        // -----------------------------------------------------------------
        data16 = 16'hCAFE;
        write16(8'h20, 32'd1);        // post_trigger_words = 1 BRAM entry after trigger entry
        write16(8'h18, 32'h00000011); // ARM | RLE_ENABLE

        repeat (204) @(negedge clk);
        data16 = 16'hBEEF;
        repeat (10) @(negedge clk);

        s16_ready = 1'b1;
        repeat (20) @(negedge clk);
        s16_ready = 1'b0;

        total_words_16 = 0;
        for (int i = 0; i < cnt16; i++) begin
            if (out16[i][31]) begin
                total_words_16 += out16[i][30:0];
            end else begin
                total_words_16 += 1 + out16[i][30:24];
            end
        end
        if (total_words_16 < 200) begin
            $display("ERROR: TAG_WIDTH=16 inline RLE truncated upper bits! Reconstructed %0d words (expected >= 200)", total_words_16);
            $fatal(1);
        end

        // -----------------------------------------------------------------
        // 2. TAG_WIDTH=8 consecutive marker coalescing in STATE_DONE:
        //    1st word 0xCAFE triggers, then 300 identical cycles emit TWO 128-word markers
        //    (at 128 and 256), then 0x1234 finishes post_trigger_words = 3!
        //    In STATE_DONE, the two consecutive 128-word markers MUST coalesce into ONE RLE_LONG!
        // -----------------------------------------------------------------
        data16 = 16'hCAFE;
        write8(8'h20, 32'd3);        // 3 post-trigger BRAM entries: marker1(128), marker2(128), data(0x1234)
        write8(8'h18, 32'h00000011); // ARM | RLE_ENABLE
        repeat (300) @(negedge clk);
        data16 = 16'h1234;
        repeat (10) @(negedge clk);

        s8_ready = 1'b1;
        repeat (20) @(negedge clk);
        s8_ready = 1'b0;

        // Must be 3 packets: DATA(0xCAFE), ONE coalesced RLE_LONG, DATA(0x1234)!
        if (cnt8 !== 3) begin
            $display("ERROR: Consecutive RLE markers were not coalesced in STATE_DONE (got %0d packets, expected 3)", cnt8);
            $fatal(1);
        end

        $display("BALANCED REGRESSIONS PASSED (words16=%0d, coalesced_pkts=%0d)", total_words_16, cnt8);
        $finish;
    end
endmodule
"#;

const DBG_FULL_REGR_TOP_LUC: &str = r#"
module dbg_full_regr_top (
    input clk,
    input rst,
    input data48[48],
    input data8[8],

    // 48-bit Full core (Sparse-Byte Delta >= 25b + Edge storage qualifier + Page rollover)
    input req48_valid,
    input req48_write,
    input req48_addr[8],
    input req48_wdata[32],
    output resp48_valid,
    output resp48_rdata[32],
    input cfg48_en,
    input cfg48_data,
    output s48_valid,
    output s48_data[32],
    input s48_ready,

    // 24-bit RAM_WIDTH (< 32!) Full core via slow-clk JTAG bridge (Gearbox flush + >16B cfg_fifo)
    input tck,
    input tdi,
    output tdo,
    input sel,
    input capture,
    input shift,
    input update,
    input jtag_reset
) {
    dbg_core_full core48 (
        #PROBE_WIDTH(48),
        #CAPTURE_WIDTH(48),
        #RAM_WIDTH(72),
        #RAM_DEPTH(16),
        #PAGE_WORDS(4),
        .clk(clk),
        .rst(rst)
    )

    dbg_core_full core24 (
        #PROBE_WIDTH(8),
        #CAPTURE_WIDTH(8),
        #RAM_WIDTH(24),
        #RAM_DEPTH(16),
        #PAGE_WORDS(4),
        .clk(clk),
        .rst(rst)
    )

    dbg_jtag_tap_bridge bridge24 (
        #STREAM_FIFO_DEPTH(16),
        .clk(clk),
        .rst(rst)
    )

    always {
        core48.data = data48
        core48.reg_req.valid = req48_valid
        core48.reg_req.write = req48_write
        core48.reg_req.addr = req48_addr
        core48.reg_req.wdata = req48_wdata
        resp48_valid = core48.reg_resp.valid
        resp48_rdata = core48.reg_resp.rdata
        core48.cfg_shift.en = cfg48_en
        core48.cfg_shift.data = cfg48_data
        s48_valid = core48.stream_out.valid
        s48_data = core48.stream_out.data
        core48.stream_ready = s48_ready

        core24.data = data8
        bridge24.tck = tck
        bridge24.tdi = tdi
        tdo = bridge24.tdo
        bridge24.sel = sel
        bridge24.capture = capture
        bridge24.shift = shift
        bridge24.update = update
        bridge24.jtag_reset = jtag_reset

        core24.reg_req = bridge24.reg_req
        bridge24.reg_resp = core24.reg_resp
        core24.cfg_shift = bridge24.cfg_shift
        bridge24.stream_out = core24.stream_out
        core24.stream_ready = bridge24.stream_ready
    }
}
"#;

fn encode_full_cfg_raw(term0: &[u8], term1: &[u8], qual: &[u8], enable_mask: &[bool]) -> Vec<u8> {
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

fn build_full_regr_tb(cfg48_edge_qual_delta: &[u8], cfg24_all8: &[u8]) -> String {
    let shift48_lines = cfg48_edge_qual_delta
        .iter()
        .map(|b| format!("shift48_byte(8'h{b:02X});"))
        .collect::<Vec<_>>()
        .join("\n        ");

    // Prepend 24 dummy zero bytes ahead of cfg24_all8 so total JTAG OP_CFG_SHIFT payload > 24 bytes
    // while TCK runs 2x FASTER than clk — exposing Bug 4.2 (16-entry cfg_fifo silent byte drop)!
    let mut padded_cfg24 = vec![0u8; 24];
    padded_cfg24.extend_from_slice(cfg24_all8);
    let jtag24_lines = padded_cfg24
        .iter()
        .map(|b| format!("jtag_fast_shift_byte(8'h{b:02X}, rx);"))
        .collect::<Vec<_>>()
        .join("\n        ");

    format!(
        r#"`timescale 1ns/1ps

module dbg_full_regr_tb;
    // Capture clock = 50 MHz (20 ns period); fast JTAG TCK = 100 MHz (10 ns period) for cfg_fifo stress!
    logic clk = 1'b0;
    logic rst = 1'b1;
    logic [47:0] data48 = 48'd0;
    logic [7:0] data8 = 8'd0;

    logic req48_valid = 0, req48_write = 0, cfg48_en = 0, cfg48_data = 0, s48_ready = 0;
    logic [7:0] req48_addr = 0;
    logic [31:0] req48_wdata = 0, resp48_rdata;
    logic resp48_valid, s48_valid;
    logic [31:0] s48_data;

    logic tck = 0, tdi = 0, tdo, sel = 0, capture = 0, shift = 0, update = 0, jtag_reset = 0;

    always #10 clk = ~clk;

    dbg_full_regr_top dut (.*);

    task automatic shift48_byte(input logic [7:0] b);
        for (int i = 0; i < 8; i++) begin
            @(negedge clk);
            cfg48_en = 1'b1;
            cfg48_data = b[i];
        end
        @(negedge clk);
        cfg48_en = 1'b0;
    endtask

    task automatic write48(input logic [7:0] addr, input logic [31:0] val);
        begin
            @(negedge clk);
            req48_valid = 1'b1; req48_write = 1'b1; req48_addr = addr; req48_wdata = val;
            @(negedge clk);
            req48_valid = 1'b0; req48_write = 1'b0;
        end
    endtask

    task automatic read48(input logic [7:0] addr, output logic [31:0] val);
        begin
            @(negedge clk);
            req48_valid = 1'b1; req48_write = 1'b0; req48_addr = addr;
            @(negedge clk);
            req48_valid = 1'b0;
            val = resp48_rdata;
        end
    endtask

    // Fast TCK (10 ns period, 2x faster than 20 ns clk!) for testing cfg_fifo > 16-byte burst
    task automatic tck_fast_pulse(input logic tdi_val, output logic tdo_val);
        begin
            tdi = tdi_val; #5; tdo_val = tdo; tck = 1'b1; #5; tck = 1'b0;
        end
    endtask

    // Normal TCK (80 ns period) for OP_REG_READ / OP_STREAM_BURST
    task automatic tck_norm_pulse(input logic tdi_val, output logic tdo_val);
        begin
            tdi = tdi_val; #40; tdo_val = tdo; tck = 1'b1; #40; tck = 1'b0;
        end
    endtask

    task automatic jtag_fast_shift_byte(input logic [7:0] tx, output logic [7:0] rx);
        logic b_out;
        begin
            rx = 8'h00;
            for (int b = 0; b < 8; b++) begin
                tck_fast_pulse(tx[b], b_out);
                rx[b] = b_out;
            end
        end
    endtask

    task automatic jtag_norm_shift_byte(input logic [7:0] tx, output logic [7:0] rx);
        logic b_out;
        begin
            rx = 8'h00;
            for (int b = 0; b < 8; b++) begin
                tck_norm_pulse(tx[b], b_out);
                rx[b] = b_out;
            end
        end
    endtask

    task automatic jtag_begin_dr();
        logic dummy;
        begin
            sel = 1'b1; capture = 1'b1; shift = 1'b0; update = 1'b0;
            tck_norm_pulse(1'b0, dummy);
            capture = 1'b0; shift = 1'b1;
        end
    endtask

    task automatic jtag_end_dr();
        logic dummy;
        begin
            shift = 1'b0; update = 1'b1;
            tck_norm_pulse(1'b0, dummy);
            update = 1'b0; sel = 1'b0;
        end
    endtask

    task automatic jtag_write_reg_id(input logic [3:0] cid, input logic [7:0] addr, input logic [31:0] val);
        logic [7:0] rx;
        begin
            jtag_begin_dr();
            jtag_norm_shift_byte(8'h80 | {{4'b0, cid}}, rx);
            jtag_norm_shift_byte(addr, rx);
            jtag_norm_shift_byte(val[7:0], rx);
            jtag_norm_shift_byte(val[15:8], rx);
            jtag_norm_shift_byte(val[23:16], rx);
            jtag_norm_shift_byte(val[31:24], rx);
            jtag_end_dr();
        end
    endtask

    task automatic jtag_read_reg(input logic [7:0] addr, output logic [31:0] val);
        logic [7:0] rx, b0, b1, b2, b3;
        begin
            jtag_begin_dr();
            jtag_norm_shift_byte(8'h40, rx);
            jtag_norm_shift_byte(addr, rx);
            jtag_norm_shift_byte(8'h00, rx);
            jtag_norm_shift_byte(8'h00, rx);
            jtag_norm_shift_byte(8'h00, b0);
            jtag_norm_shift_byte(8'h00, b1);
            jtag_norm_shift_byte(8'h00, b2);
            jtag_norm_shift_byte(8'h00, b3);
            jtag_end_dr();
            val = {{b3, b2, b1, b0}};
        end
    endtask

    logic [7:0] rx;
    logic [31:0] st48, reg24;
    logic [31:0] words48 [0:63];
    int cnt48 = 0;
    logic [575:0] page_bits;

    always @(posedge clk) begin
        if (!rst && s48_valid && s48_ready) begin
            words48[cnt48] <= s48_data;
            cnt48 <= cnt48 + 1;
        end
    end

    logic [31:0] words24 [0:15];
    int cnt24 = 0;
    logic [7:0] frame_buf [0:63];
    logic [14:0] vmask;

    initial begin
        repeat (5) @(negedge clk);
        rst = 1'b0;
        repeat (5) @(negedge clk);

        // =================================================================
        // PART A: 48-bit Full core with:
        //   - Edge-based storage qualifier: bit 0 RISING edge (TRIG_RISE) -> Exposes Bug 2.4!
        //   - Sparse-Byte Delta enabled (`adv_term_combine = 8'h80`) on 48 active bits -> Exposes Bug 2.1!
        //   - Multi-page capture (8 BRAM words = 2 pages of 4 words * 72b = 288b/page) -> Exposes Bug 2.2/2.3!
        // =================================================================
        {shift48_lines}

        write48(8'h1C, 32'd48);       // k_active = 48
        write48(8'h20, 32'd7);        // post_trigger_words = 7 -> 8 BRAM words = 2 pages of 4x72b
        write48(8'h24, 32'h8000_0000); // delta_enable = 1 (bit 31), combine_mode = 0, decim = 0
        write48(8'h18, 32'h0000_0001); // ARM (paged_mode = 1, rle_enable = 0, delta_enable = 1)

        // Generate 30 rising edges on bit 0 while changing ONLY byte 4 (bits [39:32]) each strobe!
        for (int e = 1; e <= 30; e++) begin
            @(negedge clk);
            data48 = {{8'h00, e[7:0], 31'h1234_5678, 1'b0}};
            @(negedge clk);
            data48 = {{8'h00, e[7:0], 31'h1234_5678, 1'b1}}; // rising edge on bit 0!
        end
        repeat (10) @(negedge clk);

        read48(8'h28, st48);
        if (st48[2:0] !== 3'd3) begin
            $display("ERROR: Full 48b capture with edge-based storage qualifier deadlocked in state %0d (expected DONE=3)!", st48[2:0]);
            $fatal(1);
        end

        s48_ready = 1'b1;
        repeat (40) @(negedge clk);
        s48_ready = 1'b0;

        // 8 BRAM words * 72 bits = 576 bits = 18 x 32-bit gearbox words
        if (cnt48 !== 18) begin
            $display("ERROR: Expected 18 gearbox words for 8x72b capture, got %0d", cnt48);
            $fatal(1);
        end
        for (int i = 0; i < 18; i++) begin
            page_bits[i*32 +: 32] = words48[i];
        end
        // Page 0 starts at bit 0 with Keyframe (5'b00111), seq=0 (15b), sample 1 (48b) = 68 bits.
        if (page_bits[4:0] !== 5'b00111 || page_bits[19:5] !== 15'd0) begin
            $display("ERROR: Page 0 Keyframe header invalid: prefix=%b seq=%0d", page_bits[4:0], page_bits[19:5]);
            $fatal(1);
        end
        // Token 1 at bit 68 MUST be Sparse-Byte Delta (5'b10111) with 6-bit byte_mask = 6'b01_0000 (byte 4 changed!)
        // followed by new byte 4 = 8'h02! (Before fix, active_bytes was 2 instead of 6!)
        if (page_bits[72:68] !== 5'b10111 || page_bits[78:73] !== 6'b010000 || page_bits[86:79] !== 8'h02) begin
            $display("ERROR: 48-bit Sparse-Byte Delta token corrupted! prefix=%b mask=%b byte4=0x%02x",
                page_bits[72:68], page_bits[78:73], page_bits[86:79]);
            $fatal(1);
        end
        // Page 1 starts at bit 288 (4 * 72b): MUST have Keyframe (5'b00111) and incremented seq == 1!
        if (page_bits[292:288] !== 5'b00111 || page_bits[307:293] !== 15'd1) begin
            $display("ERROR: Page 1 Keyframe header/seq invalid: prefix=%b seq=%0d",
                page_bits[292:288], page_bits[307:293]);
            $fatal(1);
        end

        // =================================================================
        // PART B: 24-bit RAM_WIDTH (< 32!) Full core via JTAG bridge:
        //   - Shift > 24 config bytes at fast TCK (2x faster than clk) -> Exposes Bug 4.2!
        //   - Verify write addressed to wrong core_id=3 is ignored -> Exposes Bug 4.5!
        //   - Capture 4 x 24b words (= 96 bits) -> Gearbox MUST output 3 x 32b words, NOT 4 -> Exposes Bug 2.6!
        // =================================================================
        jtag_begin_dr();
        jtag_fast_shift_byte(8'hC0, rx);
        {jtag24_lines}
        jtag_end_dr();
        repeat (400) @(negedge clk);

        // Write PACK_CFG = 8 on core_id = 0, then attempt bogus PACK_CFG = 1 on core_id = 3 (must be ignored!)
        jtag_write_reg_id(4'd0, 8'h1C, 32'd8);
        jtag_write_reg_id(4'd3, 8'h1C, 32'd1);
        repeat (20) @(negedge clk);
        jtag_read_reg(8'h1C, reg24);
        if (reg24 !== 32'd8) begin
            $display("ERROR: JTAG bridge executed write addressed to non-matching core_id=3 (PACK_CFG=%0d)!", reg24);
            $fatal(1);
        end

        jtag_write_reg_id(4'd0, 8'h20, 32'd3); // post_trigger_words = 3 -> 4 BRAM words of 24b = 96 bits
        jtag_write_reg_id(4'd0, 8'h24, 32'd0);
        data8 = 8'hA1;
        jtag_write_reg_id(4'd0, 8'h18, 32'h0000_0021); // ARM | RAW_BYPASS
        for (int k = 0; k < 20; k++) begin
            @(negedge clk);
            data8 = 8'hA0 + k[7:0];
        end
        repeat (20) @(negedge clk);

        jtag_read_reg(8'h28, reg24);
        if (reg24[2:0] !== 3'd3) begin
            $display("ERROR: core24 did not reach DONE (status=0x%08x, likely corrupted cfg_fifo!)", reg24);
            $fatal(1);
        end

        // Drain 1 micro-frame: 4 x 24b = 96b = EXACTLY 3 x 32-bit gearbox words!
        jtag_begin_dr();
        jtag_norm_shift_byte(8'hE0, rx);
        for (int b = 0; b < 64; b++) begin
            jtag_norm_shift_byte(8'h00, rx);
            frame_buf[b] = rx;
        end
        jtag_end_dr();

        vmask = {{frame_buf[62][6:0], frame_buf[61]}};
        for (int s = 0; s < 15; s++) begin
            if (vmask[s]) begin
                words24[cnt24] = {{
                    frame_buf[1 + s*4 + 3],
                    frame_buf[1 + s*4 + 2],
                    frame_buf[1 + s*4 + 1],
                    frame_buf[1 + s*4 + 0]
                }};
                cnt24 = cnt24 + 1;
            end
        end

        if (cnt24 !== 3) begin
            $display("ERROR: RAM_WIDTH=24 gearbox prematurely flushed between BRAM entries! Got %0d words (expected 3)", cnt24);
            $fatal(1);
        end

        $display("FULL REGRESSIONS PASSED (words48=%0d, words24=%0d)", cnt48, cnt24);
        $finish;
    end
endmodule
"#
    )
}

#[test]
fn balanced_regressions_width2_tag4_tag16_and_marker_coalescing() {
    let out = temp_dir("dbg_balanced_regr");
    let proj_dir = out.join("project");
    let src_dir = proj_dir.join("source");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(
        src_dir.join("dbg_balanced_regr_top.luc"),
        DBG_BALANCED_REGR_TOP_LUC,
    )
    .unwrap();

    let alp_path = proj_dir.join("dbg_balanced_regr.alp");
    let alp_text = serde_json::json!({
        "template": {
            "name": "Debug Balanced Regressions",
            "description": "Balanced RTL bug regression project",
            "boards": ["Alchitry Au"]
        },
        "project": {
            "type": "V1.3",
            "projectName": "Debug Balanced Regressions",
            "board": "Alchitry Au",
            "sourceFiles": [
                { "file": { "type": "DiskFile", "path": "source/dbg_balanced_regr_top.luc" }, "top": true },
                { "file": { "type": "Component", "path": "Debug/dbg_defs.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_trigger_basic.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_reg_bank.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_mem_ctrl.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_compactor.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_packer_pow2.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_word_rle.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_rle_coalescer.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_core_balanced.luc" } },
                { "file": { "type": "Component", "path": "Memory/simple_dual_port_ram.v" } }
            ],
            "constraintFiles": []
        }
    })
    .to_string();
    fs::write(&alp_path, &alp_text).unwrap();

    let mut workspace = Workspace::new();
    workspace.load_project(&alp_path, alp_text, &ComponentLibrary::default());
    let staged = stage(&mut workspace, out.join("staged")).unwrap();

    let tb_path = out.join("dbg_balanced_regr_tb.sv");
    fs::write(&tb_path, DBG_BALANCED_REGR_TB_SV).unwrap();

    run_bench_on_available_simulators(
        &out,
        &staged,
        &tb_path,
        "dbg_balanced_regr_tb",
        "BALANCED REGRESSIONS PASSED",
    );
    let _ = fs::remove_dir_all(out);
}

#[test]
fn full_regressions_edge_qual_delta48_gearbox24_and_jtag_fast_cfg() {
    // 48-bit config: all 48 bits enabled, qual[0] = Rising (3), term0 = DontCare
    let mask48 = vec![true; 48];
    let term0_48 = vec![0u8; 48];
    let term1_48 = vec![0u8; 48];
    let mut qual_48 = vec![0u8; 48];
    qual_48[0] = 3; // TRIG_RISE on bit 0!
    let cfg48 = encode_full_cfg_raw(&term0_48, &term1_48, &qual_48, &mask48);

    // 8-bit config: all 8 bits enabled, qual[7] = High (2) (matches 0xA0..0xB3!), term0 = DontCare
    let mask8 = vec![true; 8];
    let term0_8 = vec![0u8; 8];
    let term1_8 = vec![0u8; 8];
    let mut qual_8 = vec![0u8; 8];
    qual_8[7] = 2; // TRIG_HIGH on bit 7 so corrupted cfg_fifo won't match if shifted wrong!
    let cfg24 = encode_full_cfg_raw(&term0_8, &term1_8, &qual_8, &mask8);

    let out = temp_dir("dbg_full_regr");
    let proj_dir = out.join("project");
    let src_dir = proj_dir.join("source");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("dbg_full_regr_top.luc"), DBG_FULL_REGR_TOP_LUC).unwrap();

    let alp_path = proj_dir.join("dbg_full_regr.alp");
    let alp_text = serde_json::json!({
        "template": {
            "name": "Debug Full Regressions",
            "description": "Full RTL bug regression project",
            "boards": ["Alchitry Pt V2"]
        },
        "project": {
            "type": "V1.3",
            "projectName": "Debug Full Regressions",
            "board": "Alchitry Pt V2",
            "sourceFiles": [
                { "file": { "type": "DiskFile", "path": "source/dbg_full_regr_top.luc" }, "top": true },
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

    let tb_path = out.join("dbg_full_regr_tb.sv");
    fs::write(&tb_path, build_full_regr_tb(&cfg48, &cfg24)).unwrap();

    run_bench_on_available_simulators(
        &out,
        &staged,
        &tb_path,
        "dbg_full_regr_tb",
        "FULL REGRESSIONS PASSED",
    );
    let _ = fs::remove_dir_all(out);
}

const DBG_PAGE_FT_REGR_TOP_LUC: &str = r#"
module dbg_page_ft_regr_top (
    input clk,
    input rst,

    // Direct 40-bit Full core (RAM_WIDTH=44, PAGE_WORDS=4 -> tests rem_in_page > RAM_WIDTH rollover + RLE across page boundary!)
    input sample_valid,
    input sample_data[40],
    output word_valid,
    output word_data[44],

    // FT parallel FIFO transport connected to Simple core
    input ft_rxf_n,
    input ft_txe_n,
    output ft_rd_n,
    output ft_wr_n,
    input ft_data_in[8],
    output ft_data_out[8],
    output ft_oe
) {
    dbg_rle_framer framer (
        #CAPTURE_WIDTH(40),
        .clk(clk),
        .rst(rst)
    )

    dbg_bit_packer packer (
        #RAM_WIDTH(44),
        #MAX_TOK_BITS(64),
        #PAGE_WORDS(4),
        .clk(clk),
        .rst(rst)
    )

    dbg_core_simple ft_core (
        #PROBE_WIDTH(8),
        #RAM_DEPTH(16),
        .clk(clk),
        .rst(rst)
    )

    dbg_transport_ft ft_trans (
        .clk(clk),
        .rst(rst)
    )

    always {
        framer.clear = 0
        framer.raw_bypass = 0
        framer.rle_enable = 1
        framer.delta_enable = 0
        framer.k_active = 12d40
        framer.page_seq = packer.page_seq
        framer.sample_valid = sample_valid
        framer.sample_data = sample_data
        framer.sample_trig = 0

        packer.clear = 0
        packer.paged_mode = 1
        packer.flush_partial = 0
        packer.tok_valid = framer.tok_valid
        packer.tok_bits = framer.tok_bits
        packer.tok_len = framer.tok_len
        packer.tok_trig = framer.tok_trig
        packer.kf_bits = framer.kf_bits
        packer.kf_len = framer.kf_len

        word_valid = packer.word_valid
        word_data = packer.word_data

        ft_core.data = 8h55
        ft_trans.ft_rxf_n = ft_rxf_n
        ft_trans.ft_txe_n = ft_txe_n
        ft_rd_n = ft_trans.ft_rd_n
        ft_wr_n = ft_trans.ft_wr_n
        ft_trans.ft_data_in = ft_data_in
        ft_data_out = ft_trans.ft_data_out
        ft_oe = ft_trans.ft_oe

        ft_core.reg_req = ft_trans.reg_req
        ft_trans.reg_resp = ft_core.reg_resp
        ft_core.cfg_shift = ft_trans.cfg_shift
        ft_trans.stream_out = ft_core.stream_out
        ft_core.stream_ready = ft_trans.stream_ready
    }
}
"#;

const DBG_PAGE_FT_REGR_TB_SV: &str = r#"`timescale 1ns/1ps

module dbg_page_ft_regr_tb;
    logic clk = 1'b0;
    logic rst = 1'b1;

    logic sample_valid = 1'b0;
    logic [39:0] sample_data = 40'd0;
    logic word_valid;
    logic [43:0] word_data;

    logic ft_rxf_n = 1'b1;
    logic ft_txe_n = 1'b0;
    logic ft_rd_n, ft_wr_n, ft_oe;
    logic [7:0] ft_data_in = 8'hFF;
    logic [7:0] ft_data_out;

    always #5 clk = ~clk;

    dbg_page_ft_regr_top dut (.*);

    // Collect emitted 44-bit BRAM words continuously
    logic [43:0] bram_words [0:31];
    int word_cnt = 0;
    always @(posedge clk) begin
        if (!rst && word_valid) begin
            bram_words[word_cnt] <= word_data;
            word_cnt <= word_cnt + 1;
        end
    end

    task automatic push_sample(input logic [39:0] val);
        begin
            @(negedge clk);
            sample_valid = 1'b1;
            sample_data = val;
        end
    endtask

    logic [351:0] two_pages; // 8 words * 44 bits = 352 bits (Page 0 = [175:0], Page 1 = [351:176])
    int wait_cyc = 0;

    initial begin
        repeat (5) @(negedge clk);
        rst = 1'b0;
        repeat (2) @(negedge clk);

        // =================================================================
        // 1. Page-rollover when page_word_idx == PAGE_WORDS - 2 (rem_in_page > RAM_WIDTH)
        //    AND preceding RLE run crossing page boundary (Bugs 2.2 & 2.3):
        // =================================================================
        push_sample(40'h11_1111_1111); // Keyframe: 60b
        push_sample(40'h22_2222_2222); // Raw: +41b = 101b
        // 8192 repeats -> two standalone 15b Long RLE tokens (+30b = 131b -> word_idx=2, fill=43, rem_in_page=45!)
        for (int r = 0; r < 8192; r++) begin
            push_sample(40'h22_2222_2222);
        end
        // 5 more repeats of 0x2222222222, then change to 0x3333333333 -> tok_len = 6 + 41 = 47 > rem_in_page(45)!
        for (int r = 0; r < 5; r++) begin
            push_sample(40'h22_2222_2222);
        end
        push_sample(40'h33_3333_3333); // Triggers rollover at word_idx=2 with preceding 5-sample RLE run!
        // Follow immediately on the very next cycle with 4 more changed samples to fill Page 1!
        push_sample(40'h44_4444_4444);
        push_sample(40'h55_5555_5555);
        push_sample(40'h66_6666_6666);
        push_sample(40'h77_7777_7777);
        @(negedge clk);
        sample_valid = 1'b0;
        repeat (10) @(negedge clk);

        if (word_cnt < 8) begin
            $display("ERROR: Expected >= 8 packed 44b words across 2 pages, got %0d", word_cnt);
            $fatal(1);
        end
        for (int w = 0; w < 8; w++) begin
            two_pages[w*44 +: 44] = bram_words[w];
        end

        // Verify Page 0 [175:0] preserved the 5-sample Short RLE at bit 131..136 (`2'b01` + `4'd4`) before EOP 1-padding!
        if (two_pages[132:131] !== 2'b01 || two_pages[136:133] !== 4'd4) begin
            $display("ERROR: Preceding Short RLE run was dropped at page boundary! bits[136:131]=%b", two_pages[136:131]);
            $fatal(1);
        end
        // Verify Page 1 starts cleanly at bit 176 with Keyframe prefix 5'b00111, seq=1, data=0x33_3333_3333 (NOT all-1s poisoned acc!)
        if (two_pages[180:176] !== 5'b00111 || two_pages[195:181] !== 15'd1 || two_pages[235:196] !== 40'h33_3333_3333) begin
            $display("ERROR: Page 1 corrupted after word_idx < PAGE_WORDS-1 rollover! prefix=%b seq=%0d sample=0x%010x",
                two_pages[180:176], two_pages[195:181], two_pages[235:196]);
            $fatal(1);
        end
        // Verify Sample 0x44_4444_4444 arrived right after Page 1 Keyframe at bit 236 (`1'b0` + `40'h44_4444_4444`)!
        if (two_pages[236] !== 1'b0 || two_pages[276:237] !== 40'h44_4444_4444) begin
            $display("ERROR: Token following multi-word EOP rollover was dropped or corrupted! bit236=%b sample=0x%010x",
                two_pages[236], two_pages[276:237]);
            $fatal(1);
        end

        // =================================================================
        // 2. FT245/FT600 Sync FIFO bus turnaround test (Bug 4.6):
        //    Model real FTDI sync FIFO: FTDI keeps invalid bus data `8'hFF` on the cycle `ft_rxf_n`
        //    first drops low until it observes `ft_oe == 1` across 1 clock edge!
        // =================================================================
        @(negedge clk);
        ft_rxf_n = 1'b0;
        ft_data_in = 8'hFF; // FTDI hasn't turned on drivers yet on cycle 0!
        #1;
        if (ft_rd_n === 1'b0) begin
            $display("ERROR: dbg_transport_ft asserted ft_rd_n=0 on cycle 0 before 1-cycle FTDI OE turnaround!");
            $fatal(1);
        end
        // After 1 posedge clk turnaround with ft_oe == 1, FTDI drives OP_STATUS (8'h00)
        @(negedge clk);
        ft_data_in = 8'h00;
        wait_cyc = 0;
        while (ft_rd_n !== 1'b0 && wait_cyc < 20) begin
            @(negedge clk);
            wait_cyc = wait_cyc + 1;
        end
        if (ft_rd_n !== 1'b0) begin
            $display("ERROR: dbg_transport_ft never asserted ft_rd_n=0 after OE turnaround!");
            $fatal(1);
        end
        // Allow posedge clk to sample OP_STATUS (8'h00), then deassert ft_rxf_n
        @(negedge clk);
        ft_rxf_n = 1'b1;
        ft_data_in = 8'hFF;

        // Wait for status reply byte (low nibble 0xA)
        wait_cyc = 0;
        while (ft_wr_n !== 1'b0 && wait_cyc < 20) begin
            @(negedge clk);
            wait_cyc = wait_cyc + 1;
        end
        if (ft_wr_n !== 1'b0 || ft_data_out[3:0] !== 4'hA) begin
            $display("ERROR: dbg_transport_ft returned corrupted or missing status byte (wr_n=%b data=0x%02x)", ft_wr_n, ft_data_out);
            $fatal(1);
        end

        $display("PAGE ROLLOVER AND FT REGRESSIONS PASSED");
        $finish;
    end
endmodule
"#;

#[test]
fn full_page_rollover_rle_and_ft_turnaround_regressions() {
    let out = temp_dir("dbg_page_ft_regr");
    let proj_dir = out.join("project");
    let src_dir = proj_dir.join("source");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(
        src_dir.join("dbg_page_ft_regr_top.luc"),
        DBG_PAGE_FT_REGR_TOP_LUC,
    )
    .unwrap();

    let alp_path = proj_dir.join("dbg_page_ft_regr.alp");
    let alp_text = serde_json::json!({
        "template": {
            "name": "Debug Page & FT Regressions",
            "description": "Page rollover & FT turnaround regression project",
            "boards": ["Alchitry Au"]
        },
        "project": {
            "type": "V1.3",
            "projectName": "Debug Page & FT Regressions",
            "board": "Alchitry Au",
            "sourceFiles": [
                { "file": { "type": "DiskFile", "path": "source/dbg_page_ft_regr_top.luc" }, "top": true },
                { "file": { "type": "Component", "path": "Debug/dbg_defs.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_rle_framer.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_bit_packer.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_trigger_basic.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_reg_bank.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_mem_ctrl.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_core_simple.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_transport_ft.luc" } },
                { "file": { "type": "Component", "path": "Memory/simple_dual_port_ram.v" } }
            ],
            "constraintFiles": []
        }
    })
    .to_string();
    fs::write(&alp_path, &alp_text).unwrap();

    let mut workspace = Workspace::new();
    workspace.load_project(&alp_path, alp_text, &ComponentLibrary::default());
    let staged = stage(&mut workspace, out.join("staged")).unwrap();

    let tb_path = out.join("dbg_page_ft_regr_tb.sv");
    fs::write(&tb_path, DBG_PAGE_FT_REGR_TB_SV).unwrap();

    run_bench_on_available_simulators(
        &out,
        &staged,
        &tb_path,
        "dbg_page_ft_regr_tb",
        "PAGE ROLLOVER AND FT REGRESSIONS PASSED",
    );
    let _ = fs::remove_dir_all(out);
}
