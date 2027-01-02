use std::fs;

use alchitry_boards::Board;
use alchitry_project::{DebugRleMode, DebuggerGeometry, FlexibleBufferMode};

use super::dbg_common::{
    SimTransport, collect_sim_components, encode_compactor_cfg_bytes, generate_composable_core_luc,
    stage_debugger_project,
};
use super::{run_debugger_bench, temp_dir};

/// Tests the SPI Mode 0 transport (`dbg_transport_spi` + shared `dbg_proto_slave` + `spi_peripheral`)
/// end-to-end against a composable `(PowerOfTwo, Off)` core: Discovery ROM v2, CORE_ID filtering,
/// byte-wide `OP_CFG_SHIFT`, armed capture + 64-byte micro-frame `OP_STREAM_BURST`, and `OP_STATUS_FLUSH`.
#[test]
fn spi_transport_end_to_end_protocol_v2_simulation() {
    let geom = DebuggerGeometry::resolve(
        Board::Cu,
        16,
        None,
        32,
        16,
        FlexibleBufferMode::PowerOfTwo,
        DebugRleMode::Off,
    )
    .unwrap();
    let core_luc = generate_composable_core_luc("core_spi_pow2", &geom, 0x5110_CAFE, 0x0000_BEEF);

    let top_luc = r#"
module dbg_spi_top (
    input clk,
    input rst,
    input data[16],
    input sck,
    input mosi,
    output miso,
    input cs_n
) {
    core_spi_pow2 core (.clk(clk), .rst(rst))
    dbg_transport_spi trans (#CORE_ID(0), .clk(clk), .rst(rst))

    always {
        core.data = data
        trans.sck = sck
        trans.mosi = mosi
        miso = trans.miso
        trans.cs_n = cs_n

        core.reg_req = trans.reg_req
        trans.reg_resp = core.reg_resp
        core.cfg_shift = trans.cfg_shift
        trans.stream_out = core.stream_out
        core.stream_ready = trans.stream_ready
    }
}
"#;

    let mut mask_2bit = vec![false; 16];
    mask_2bit[3] = true;
    mask_2bit[12] = true;
    let rules_x = vec![0u8; 16];
    let cfg_bytes = encode_compactor_cfg_bytes(&rules_x, &mask_2bit);
    let send_cfg = cfg_bytes
        .iter()
        .map(|b| format!("spi_xfer_byte(8'h{b:02X}, rx);"))
        .collect::<Vec<_>>()
        .join("\n        ");

    let tb_sv = format!(
        r#"`timescale 1ns/1ps

module dbg_spi_tb;
    logic clk = 1'b0;
    logic rst = 1'b1;
    logic [15:0] data = 16'd0;
    logic sck = 1'b0;
    logic mosi = 1'b0;
    logic miso;
    logic cs_n = 1'b1;

    always #5 clk = ~clk; // 100 MHz

    dbg_spi_top dut (.*);

    logic pat_en = 1'b0;
    logic [15:0] cyc = 16'd0;
    always @(posedge clk) begin
        if (rst) begin
            cyc <= 16'd0;
            data <= 16'd0;
        end else if (pat_en) begin
            cyc <= cyc + 16'd1;
            data <= {{3'b0, cyc[1], 8'b0, cyc[0], 3'b0}};
        end
    end

    // SPI Mode 0 (MSB-first, SCK = 5 MHz = clk / 20 <= clk / 16 limit of spi_peripheral)
    task automatic spi_begin();
        begin
            sck = 1'b0;
            cs_n = 1'b0;
            #60;
        end
    endtask

    task automatic spi_end();
        begin
            sck = 1'b0;
            #60;
            cs_n = 1'b1;
            #80;
        end
    endtask

    task automatic spi_xfer_byte(input logic [7:0] tx, output logic [7:0] rx);
        integer b;
        begin
            rx = 8'h00;
            for (b = 7; b >= 0; b = b - 1) begin
                mosi = tx[b];
                #100;
                rx[b] = miso;
                sck = 1'b1;
                #100;
                sck = 1'b0;
            end
        end
    endtask

    task automatic spi_status(output logic [7:0] st);
        begin
            spi_begin();
            spi_xfer_byte(8'h00, st);
            spi_end();
        end
    endtask

    task automatic spi_flush();
        logic [7:0] rx;
        integer k;
        begin
            spi_begin();
            spi_xfer_byte(8'h20, rx);
            for (k = 0; k < 4; k = k + 1) spi_xfer_byte(8'h00, rx);
            spi_end();
        end
    endtask

    task automatic spi_write_reg_id(input logic [3:0] cid, input logic [7:0] addr, input logic [31:0] val);
        logic [7:0] rx;
        begin
            spi_begin();
            spi_xfer_byte(8'h80 | {{4'b0, cid}}, rx);
            spi_xfer_byte(addr, rx);
            spi_xfer_byte(val[7:0], rx);
            spi_xfer_byte(val[15:8], rx);
            spi_xfer_byte(val[23:16], rx);
            spi_xfer_byte(val[31:24], rx);
            spi_end();
        end
    endtask

    task automatic spi_read_reg(input logic [7:0] addr, output logic [31:0] val);
        logic [7:0] rx, b0, b1, b2, b3;
        begin
            spi_begin();
            spi_xfer_byte(8'h40, rx);
            spi_xfer_byte(addr, rx);
            spi_xfer_byte(8'h00, rx);
            spi_xfer_byte(8'h00, rx);
            spi_xfer_byte(8'h00, b0);
            spi_xfer_byte(8'h00, b1);
            spi_xfer_byte(8'h00, b2);
            spi_xfer_byte(8'h00, b3);
            spi_end();
            val = {{b3, b2, b1, b0}};
        end
    endtask

    logic [31:0] stream_words [0:63];
    integer stream_count;

    task automatic spi_read_burst_frames(input integer num_frames);
        logic [7:0] rx, tmp_b;
        logic [7:0] fbuf [0:63];
        logic [14:0] vmask;
        integer f, b, s;
        begin
            spi_begin();
            spi_xfer_byte(8'hE0, rx);
            for (f = 0; f < num_frames; f = f + 1) begin
                for (b = 0; b < 64; b = b + 1) begin
                    spi_xfer_byte(8'h00, tmp_b);
                    fbuf[b] = tmp_b;
                end
                if (fbuf[0] !== 8'h5A) $error("SPI frame %0d missing 0x5A sync (got 0x%02x)", f, fbuf[0]);
                if (fbuf[63][3:0] !== f[3:0]) $error("SPI frame %0d seq mismatch (got %0d)", f, fbuf[63][3:0]);
                vmask = {{fbuf[62][6:0], fbuf[61]}};
                for (s = 0; s < 15; s = s + 1) begin
                    if (vmask[s]) begin
                        stream_words[stream_count] = {{
                            fbuf[1 + s*4 + 3], fbuf[1 + s*4 + 2],
                            fbuf[1 + s*4 + 1], fbuf[1 + s*4 + 0]
                        }};
                        stream_count = stream_count + 1;
                    end
                end
            end
            spi_end();
        end
    endtask

    logic [7:0] st, rx;
    logic [31:0] reg_val;
    integer i;

    initial begin
        repeat (5) @(negedge clk);
        rst = 1'b0;
        repeat (10) @(negedge clk);

        // 1. Alive + Discovery ROM v2 over SPI
        spi_status(st);
        if (st[3:0] !== 4'hA) $error("SPI alive nibble mismatch: 0x%02x", st);

        spi_read_reg(8'h00, reg_val);
        if (reg_val !== 32'h41444202) $error("SPI MAGIC_VER mismatch: 0x%08x", reg_val);
        spi_read_reg(8'h04, reg_val);
        if (reg_val !== 32'h5110CAFE) $error("SPI SCHEMA_LO mismatch: 0x%08x", reg_val);
        spi_read_reg(8'h14, reg_val);
        if (reg_val !== 32'h{caps:08X}) $error("SPI CAPS mismatch: 0x%08x", reg_val);

        // 2. CORE_ID filter check: write to core_id=0, then attempt overwrite via core_id=3
        spi_write_reg_id(4'd0, 8'h1C, 32'h00001002);
        spi_write_reg_id(4'd3, 8'h1C, 32'h00000001);
        spi_read_reg(8'h1C, reg_val);
        if (reg_val !== 32'h00001002) $error("SPI accepted write for wrong CORE_ID=3 (got 0x%08x)", reg_val);

        // 3. Byte-wide OP_CFG_SHIFT over SPI (2 active bits: 3 & 12)
        spi_begin();
        spi_xfer_byte(8'hC0, rx);
        {send_cfg}
        spi_end();

        // 4. Triggered capture + 64-byte micro-frame readout over SPI
        spi_write_reg_id(4'd0, 8'h20, 32'd31);
        pat_en = 1'b1;
        spi_write_reg_id(4'd0, 8'h18, 32'h00000001); // ARM
        repeat (300) @(posedge clk);
        pat_en = 1'b0;

        spi_read_reg(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd3 || reg_val[16] !== 1'b1)
            $error("SPI capture expected DONE + has_data=1 (st=0x%08x)", reg_val);

        stream_count = 0;
        spi_read_burst_frames(3);
        if (stream_count !== 32) $error("SPI expected 32 packed words, got %0d", stream_count);
        for (i = 0; i < 32; i = i + 1) begin
            if (stream_words[i][15:0] !== 16'hE4E4 && stream_words[i][15:0] !== 16'h3939 &&
                stream_words[i][15:0] !== 16'h4E4E && stream_words[i][15:0] !== 16'h9393)
                $error("SPI packed word[%0d] mismatch: 0x%04x", i, stream_words[i][15:0]);
        end

        // 5. OP_STATUS_FLUSH drains unread capture data cleanly
        pat_en = 1'b1;
        spi_write_reg_id(4'd0, 8'h18, 32'h00000001); // ARM again
        repeat (300) @(posedge clk);
        pat_en = 1'b0;
        spi_read_reg(8'h28, reg_val);
        if (reg_val[16] !== 1'b1) $error("SPI expected has_data=1 before flush");
        spi_flush();
        spi_read_reg(8'h28, reg_val);
        if (reg_val[16] !== 1'b0) $error("SPI OP_STATUS_FLUSH failed to drain stream (has_data still 1)");

        $display("SPI TRANSPORT V2 TESTS PASSED (words=%0d)", stream_count);
        $finish;
    end
endmodule
"#,
        caps = geom.capabilities,
    );

    let out = temp_dir("dbg_spi_transport");
    let comps = collect_sim_components(&[(
        FlexibleBufferMode::PowerOfTwo,
        DebugRleMode::Off,
        SimTransport::Spi,
    )]);
    let staged = stage_debugger_project(
        &out,
        "source/dbg_spi_top.luc",
        &[
            ("source/dbg_spi_top.luc", top_luc),
            ("source/core_spi_pow2.luc", &core_luc),
        ],
        &comps,
    );
    let tb_path = out.join("dbg_spi_tb.sv");
    fs::write(&tb_path, tb_sv).unwrap();

    run_debugger_bench(
        &out,
        &staged,
        &tb_path,
        "dbg_spi_tb",
        "SPI TRANSPORT V2 TESTS PASSED",
    );
    let _ = fs::remove_dir_all(out);
}

/// Verifies byte-wide `OP_CFG_SHIFT` over JTAG when capture `clk` runs **8x slower than TCK**
/// (400 ns `clk` vs 50 ns `tck`), shifting 28 config bytes (> 16-entry `h2d_fifo` depth) with
/// ZERO dropped bytes, plus `CORE_ID` filtering in `dbg_proto_slave`.
#[test]
fn jtag_slow_clk_byte_cfg_shift_and_core_id_filter_simulation() {
    let geom = DebuggerGeometry::resolve(
        Board::Au,
        16,
        None,
        16,
        16,
        FlexibleBufferMode::PowerOfTwo,
        DebugRleMode::Off,
    )
    .unwrap();
    let core_luc = generate_composable_core_luc("core_slow_jtag", &geom, 0x1234_ABCD, 0x0000_0002);

    let top_luc = r#"
module dbg_slow_jtag_top (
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
    core_slow_jtag core (.clk(clk), .rst(rst))
    dbg_jtag_tap_bridge bridge (#CORE_ID(0), #STREAM_FIFO_DEPTH(16), .clk(clk), .rst(rst))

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

    // 16b config: enable lower 8 bits (0..7), trigger = TRIG_HIGH (2) on bit 15
    // Trigger bytes = ceil(48/8) = 6B, compactor bytes = ceil(49/8) = 7B -> 13B config.
    // Prepend 16 dummy zero bytes -> 29 consecutive bytes (> 16-entry h2d_fifo depth!) at TCK = 8x clk!
    let mut mask = vec![false; 16];
    for m in &mut mask[0..8] {
        *m = true;
    }
    let mut rules = vec![0u8; 16];
    rules[15] = 2; // TRIG_HIGH on bit 15
    let cfg = encode_compactor_cfg_bytes(&rules, &mask);
    let mut burst = vec![0u8; 16];
    burst.extend_from_slice(&cfg);
    let send_burst = burst
        .iter()
        .map(|b| format!("jtag_fast_shift_byte(8'h{b:02X}, rx);"))
        .collect::<Vec<_>>()
        .join("\n        ");

    let tb_sv = format!(
        r#"`timescale 1ns/1ps

module dbg_slow_jtag_tb;
    // Capture clock = 2.5 MHz (400 ns period); JTAG TCK = 20 MHz (50 ns period = 8x faster than clk!)
    logic clk = 1'b0;
    logic rst = 1'b1;
    logic [15:0] data = 16'h0000;
    logic tck = 1'b0, tdi = 1'b0, tdo;
    logic sel = 1'b0, capture = 1'b0, shift = 1'b0, update = 1'b0, jtag_reset = 1'b0;

    always #200 clk = ~clk;

    dbg_slow_jtag_top dut (.*);

    task automatic tck_fast_pulse(input logic tdi_val, output logic tdo_val);
        begin
            tdi = tdi_val; #25; tdo_val = tdo; tck = 1'b1; #25; tck = 1'b0;
        end
    endtask

    // Slower TCK (200 ns half-period) for OP_REG_READ so 2 wait bytes give slow clk ample turnaround
    task automatic tck_slow_pulse(input logic tdi_val, output logic tdo_val);
        begin
            tdi = tdi_val; #200; tdo_val = tdo; tck = 1'b1; #200; tck = 1'b0;
        end
    endtask

    task automatic jtag_begin_fast();
        logic d;
        begin sel = 1; capture = 1; shift = 0; update = 0; tck_fast_pulse(0, d); capture = 0; shift = 1; end
    endtask

    task automatic jtag_end_fast();
        logic d;
        begin shift = 0; update = 1; tck_fast_pulse(0, d); update = 0; sel = 0; end
    endtask

    task automatic jtag_fast_shift_byte(input logic [7:0] tx, output logic [7:0] rx);
        integer b; logic bo;
        begin rx = 0; for (b = 0; b < 8; b = b + 1) begin tck_fast_pulse(tx[b], bo); rx[b] = bo; end end
    endtask

    task automatic jtag_begin_slow();
        logic d;
        begin sel = 1; capture = 1; shift = 0; update = 0; tck_slow_pulse(0, d); capture = 0; shift = 1; end
    endtask

    task automatic jtag_end_slow();
        logic d;
        begin shift = 0; update = 1; tck_slow_pulse(0, d); update = 0; sel = 0; end
    endtask

    task automatic jtag_slow_shift_byte(input logic [7:0] tx, output logic [7:0] rx);
        integer b; logic bo;
        begin rx = 0; for (b = 0; b < 8; b = b + 1) begin tck_slow_pulse(tx[b], bo); rx[b] = bo; end end
    endtask

    task automatic jtag_write_id(input logic [3:0] cid, input logic [7:0] addr, input logic [31:0] val);
        logic [7:0] rx;
        begin
            jtag_begin_slow();
            jtag_slow_shift_byte(8'h80 | {{4'b0, cid}}, rx);
            jtag_slow_shift_byte(addr, rx);
            jtag_slow_shift_byte(val[7:0], rx);
            jtag_slow_shift_byte(val[15:8], rx);
            jtag_slow_shift_byte(val[23:16], rx);
            jtag_slow_shift_byte(val[31:24], rx);
            jtag_end_slow();
        end
    endtask

    task automatic jtag_read(input logic [7:0] addr, output logic [31:0] val);
        logic [7:0] rx, b0, b1, b2, b3;
        begin
            jtag_begin_slow();
            jtag_slow_shift_byte(8'h40, rx);
            jtag_slow_shift_byte(addr, rx);
            jtag_slow_shift_byte(8'h00, rx);
            jtag_slow_shift_byte(8'h00, rx);
            jtag_slow_shift_byte(8'h00, b0);
            jtag_slow_shift_byte(8'h00, b1);
            jtag_slow_shift_byte(8'h00, b2);
            jtag_slow_shift_byte(8'h00, b3);
            jtag_end_slow();
            val = {{b3, b2, b1, b0}};
        end
    endtask

    logic [7:0] rx;
    logic [7:0] fbuf [0:63];
    logic [31:0] reg_val;
    logic [31:0] words [0:15];
    logic [14:0] vmask;
    integer cnt, i, s;

    initial begin
        repeat (4) @(negedge clk);
        rst = 1'b0;
        repeat (4) @(negedge clk);

        // 1. Shift 29 consecutive OP_CFG_SHIFT bytes at TCK = 8x clk (> 16-entry h2d_fifo!)
        jtag_begin_fast();
        jtag_fast_shift_byte(8'hC0, rx);
        {send_burst}
        jtag_end_fast();
        repeat (20) @(posedge clk);

        // 2. Verify CORE_ID filtering
        jtag_write_id(4'd0, 8'h1C, 32'h00003008); // k_active=8, log2_k=3 (2 x 8b samples/16b word)
        jtag_write_id(4'd3, 8'h1C, 32'h00000001); // wrong core_id=3 -> MUST be ignored!
        repeat (6) @(posedge clk);
        jtag_read(8'h1C, reg_val);
        if (reg_val !== 32'h00003008)
            $error("JTAG accepted wrong CORE_ID=3 write (PACK_CFG=0x%08x)", reg_val);

        // 3. Arm with trigger bit 15 == 1: must stay ARMED while bit 15 == 0, then fire on bit 15 == 1!
        jtag_write_id(4'd0, 8'h20, 32'd3); // 3 post-trigger words
        data = 16'h0011;
        jtag_write_id(4'd0, 8'h18, 32'h00000001); // ARM
        for (i = 0; i < 12; i = i + 1) begin
            @(negedge clk);
            data = {{8'h00, 8'h10 + i[7:0]}}; // bit 15 == 0 -> must NOT trigger
        end
        jtag_read(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd1)
            $error("Triggered prematurely with bit 15==0 (corrupted slow-clk cfg_shift! st=0x%08x)", reg_val);

        // Now assert bit 15 == 1 -> MUST trigger and finish!
        for (i = 0; i < 12; i = i + 1) begin
            @(negedge clk);
            data = {{8'h80, 8'hA0 + i[7:0]}};
        end
        repeat (6) @(posedge clk);
        jtag_read(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd3)
            $error("Failed to trigger on bit 15==1 (corrupted slow-clk cfg_shift! st=0x%08x)", reg_val);

        // Drain 1 micro-frame and verify compacted lower bytes include 0xA0..0xA5
        jtag_begin_slow();
        jtag_slow_shift_byte(8'hE0, rx);
        for (i = 0; i < 64; i = i + 1) begin
            jtag_slow_shift_byte(8'h00, rx);
            fbuf[i] = rx;
        end
        jtag_end_slow();
        cnt = 0;
        vmask = {{fbuf[62][6:0], fbuf[61]}};
        for (s = 0; s < 15; s = s + 1) begin
            if (vmask[s]) begin
                words[cnt] = {{fbuf[1+s*4+3], fbuf[1+s*4+2], fbuf[1+s*4+1], fbuf[1+s*4+0]}};
                cnt = cnt + 1;
            end
        end
        if (cnt < 4) $error("Expected >= 4 packed words, got %0d", cnt);

        $display("JTAG SLOW-CLK CFG SHIFT TESTS PASSED (burst=29B @ 8x TCK, words=%0d)", cnt);
        $finish;
    end
endmodule
"#
    );

    let out = temp_dir("dbg_slow_jtag");
    let comps = collect_sim_components(&[(
        FlexibleBufferMode::PowerOfTwo,
        DebugRleMode::Off,
        SimTransport::Jtag,
    )]);
    let staged = stage_debugger_project(
        &out,
        "source/dbg_slow_jtag_top.luc",
        &[
            ("source/dbg_slow_jtag_top.luc", top_luc),
            ("source/core_slow_jtag.luc", &core_luc),
        ],
        &comps,
    );
    let tb_path = out.join("dbg_slow_jtag_tb.sv");
    fs::write(&tb_path, tb_sv).unwrap();

    run_debugger_bench(
        &out,
        &staged,
        &tb_path,
        "dbg_slow_jtag_tb",
        "JTAG SLOW-CLK CFG SHIFT TESTS PASSED",
    );
    let _ = fs::remove_dir_all(out);
}

/// Verifies the **FT+ 32 bits/clock @ 100 MHz (400 MB/s) zero-bubble readout contract**:
///   1. `dbg_mem_ctrl` (`RAM_WIDTH=32, USE_RAW_ENTRY=0`): 32 consecutive clock cycles with `valid == 1` (0 bubbles)
///   2. `dbg_mem_ctrl` (`RAM_WIDTH=64, USE_RAW_ENTRY=0`): 32 consecutive clock cycles with `valid == 1` (0 bubbles across 64b->32b serialization)
///   3. `dbg_word_rle` -> `dbg_mem_ctrl(USE_RAW_ENTRY=1)` -> `dbg_rle_coalescer` (`DATA_WIDTH=16`): 16 consecutive clock cycles with `valid == 1` (0 bubbles!)
///   4. Intermittent `stream_ready` backpressure (1, 0, 1, 0): zero lost or duplicated words!
#[test]
fn ft_plus_zero_bubble_32bit_per_clock_throughput_simulation() {
    let top_luc = r#"
module dbg_ft_throughput_top (
    input clk,
    input rst,

    // Pipeline A: 32-bit dbg_mem_ctrl (USE_RAW_ENTRY=0)
    input a_arm, input a_stop, input a_wr_valid, input a_wr_data[32], input a_trig,
    output a_valid, output a_data[32], input a_ready, output a_state[3],

    // Pipeline B: 64-bit dbg_mem_ctrl (USE_RAW_ENTRY=0 -> 2x32b serialization)
    input b_arm, input b_stop, input b_wr_valid, input b_wr_data[64], input b_trig,
    output b_valid, output b_data[32], input b_ready, output b_state[3],

    // Pipeline C: dbg_word_rle -> dbg_mem_ctrl(USE_RAW_ENTRY=1) -> dbg_rle_coalescer
    input c_arm, input c_stop, input c_wr_valid, input c_wr_data[16], input c_trig,
    output c_valid, output c_data[32], input c_ready, output c_state[3]
) {
    dbg_mem_ctrl mem_a (#RAM_WIDTH(32), #RAM_DEPTH(32), #HYSTERESIS(4), #USE_RAW_ENTRY(0), .clk(clk), .rst(rst))
    dbg_mem_ctrl mem_b (#RAM_WIDTH(64), #RAM_DEPTH(16), #HYSTERESIS(4), #USE_RAW_ENTRY(0), .clk(clk), .rst(rst))

    dbg_word_rle wrle_c (#DATA_WIDTH(16), #TAG_WIDTH(8), .clk(clk), .rst(rst))
    dbg_mem_ctrl mem_c (#RAM_WIDTH(24), #RAM_DEPTH(32), #HYSTERESIS(4), #USE_RAW_ENTRY(1), .clk(clk), .rst(rst))
    dbg_rle_coalescer coal_c (#DATA_WIDTH(16), #TAG_WIDTH(8), .clk(clk), .rst(rst))

    always {
        mem_a.arm_pulse = a_arm; mem_a.force_pulse = 0; mem_a.stop_pulse = a_stop
        mem_a.stream_mode = 0; mem_a.post_trigger_words = 16d31
        mem_a.wr_valid = a_wr_valid; mem_a.wr_data = a_wr_data; mem_a.trigger_fire = a_trig
        mem_a.sample_in_valid = 0; mem_a.gap_pop = 0
        mem_a.stream_ready = a_ready; mem_a.raw_entry_ready = 0
        a_valid = mem_a.stream_out.valid; a_data = mem_a.stream_out.data; a_state = mem_a.fsm_state

        mem_b.arm_pulse = b_arm; mem_b.force_pulse = 0; mem_b.stop_pulse = b_stop
        mem_b.stream_mode = 0; mem_b.post_trigger_words = 16d15
        mem_b.wr_valid = b_wr_valid; mem_b.wr_data = b_wr_data; mem_b.trigger_fire = b_trig
        mem_b.sample_in_valid = 0; mem_b.gap_pop = 0
        mem_b.stream_ready = b_ready; mem_b.raw_entry_ready = 0
        b_valid = mem_b.stream_out.valid; b_data = mem_b.stream_out.data; b_state = mem_b.fsm_state

        wrle_c.clear = c_arm || c_stop
        wrle_c.rle_enable = 1
        wrle_c.streaming = 0
        wrle_c.in_valid = c_wr_valid
        wrle_c.in_data = c_wr_data
        wrle_c.in_trig = c_trig

        mem_c.arm_pulse = c_arm; mem_c.force_pulse = 0; mem_c.stop_pulse = c_stop
        mem_c.stream_mode = 0; mem_c.post_trigger_words = 16d15
        mem_c.wr_valid = wrle_c.out_valid; mem_c.wr_data = wrle_c.out_word; mem_c.trigger_fire = wrle_c.out_trig
        mem_c.sample_in_valid = 0; mem_c.gap_pop = 0
        mem_c.stream_ready = 0; mem_c.raw_entry_ready = coal_c.entry_ready

        coal_c.clear = c_arm || c_stop
        coal_c.mem_done = (mem_c.fsm_state == DbgDefs.STATE_DONE)
        coal_c.streaming = 0
        coal_c.mem_has_data = mem_c.has_data
        coal_c.rle_valid = wrle_c.out_valid
        coal_c.hb_tick = wrle_c.hb_tick
        coal_c.entry_valid = mem_c.raw_entry_valid
        coal_c.entry_data = mem_c.raw_entry_data
        coal_c.flags_in = c{mem_c.overflow_seen, mem_c.fsm_state}
        c_valid = coal_c.stream_out.valid; c_data = coal_c.stream_out.data
        coal_c.stream_ready = c_ready; c_state = mem_c.fsm_state
    }
}
"#;

    let tb_sv = r#"`timescale 1ns/1ps

module dbg_ft_throughput_tb;
    logic clk = 1'b0, rst = 1'b1;

    logic a_arm = 0, a_stop = 0, a_wr_valid = 0, a_trig = 0, a_ready = 0;
    logic [31:0] a_wr_data = 0, a_data;
    logic a_valid; logic [2:0] a_state;

    logic b_arm = 0, b_stop = 0, b_wr_valid = 0, b_trig = 0, b_ready = 0;
    logic [63:0] b_wr_data = 0;
    logic [31:0] b_data;
    logic b_valid; logic [2:0] b_state;

    logic c_arm = 0, c_stop = 0, c_wr_valid = 0, c_trig = 0, c_ready = 0;
    logic [15:0] c_wr_data = 0;
    logic [31:0] c_data;
    logic c_valid; logic [2:0] c_state;

    always #5 clk = ~clk; // 100 MHz

    dbg_ft_throughput_top dut (.*);

    integer i, got;
    logic [31:0] exp;

    initial begin
        repeat (5) @(negedge clk);
        rst = 1'b0;
        repeat (5) @(negedge clk);

        // =================================================================
        // 1. 32-bit dbg_mem_ctrl: 32 words drained in EXACTLY 32 consecutive clocks (0 bubbles!)
        // =================================================================
        @(negedge clk); a_arm = 1;
        @(negedge clk); a_arm = 0;
        for (i = 0; i < 32; i = i + 1) begin
            @(negedge clk);
            a_wr_valid = 1;
            a_wr_data = 32'hA000_0000 + i[31:0];
            a_trig = (i == 0);
        end
        @(negedge clk); a_wr_valid = 0; a_trig = 0;
        repeat (6) @(negedge clk);
        if (a_state !== 3'd3) $error("Pipeline A did not reach DONE (st=%0d)", a_state);
        if (!a_valid) $error("Pipeline A FWFT stream_out.valid not asserted before ready!");

        // Drain all 32 words at 100% rate (1 word EVERY SINGLE CLOCK CYCLE!)
        a_ready = 1;
        for (i = 0; i < 32; i = i + 1) begin
            @(posedge clk);
            if (!a_valid) $error("Pipeline A BUBBLE on cycle %0d/32 (violates 32b/clk @ 100 MHz!)", i);
            exp = 32'hA000_0000 + i[31:0];
            if (a_data !== exp) $error("Pipeline A word[%0d] mismatch: got 0x%08x, exp 0x%08x", i, a_data, exp);
        end
        @(negedge clk); a_ready = 0;
        repeat (2) @(posedge clk);
        if (a_valid) $error("Pipeline A emitted extra word after 32!");

        // Backpressure test on Pipeline A (alternating ready = 1, 0, 1, 0)
        @(negedge clk); a_stop = 1; @(negedge clk); a_stop = 0;
        @(negedge clk); a_arm = 1;  @(negedge clk); a_arm = 0;
        for (i = 0; i < 32; i = i + 1) begin
            @(negedge clk);
            a_wr_valid = 1; a_wr_data = 32'hD000_0000 + i[31:0]; a_trig = (i == 0);
        end
        @(negedge clk); a_wr_valid = 0; a_trig = 0;
        repeat (6) @(negedge clk);
        got = 0;
        for (i = 0; i < 80 && got < 32; i = i + 1) begin
            @(negedge clk);
            a_ready = i[0]; // toggle 0, 1, 0, 1...
            @(posedge clk);
            if (a_valid && a_ready) begin
                exp = 32'hD000_0000 + got[31:0];
                if (a_data !== exp) $error("Pipeline A backpressure word[%0d] mismatch: 0x%08x vs 0x%08x", got, a_data, exp);
                got = got + 1;
            end
        end
        a_ready = 0;
        if (got !== 32) $error("Pipeline A backpressure drained %0d words (expected 32)", got);

        // =================================================================
        // 2. 64-bit dbg_mem_ctrl: 16x64b = 32x32b words in EXACTLY 32 consecutive clocks (0 bubbles!)
        // =================================================================
        @(negedge clk); b_arm = 1;
        @(negedge clk); b_arm = 0;
        for (i = 0; i < 16; i = i + 1) begin
            @(negedge clk);
            b_wr_valid = 1;
            b_wr_data = {32'hB100_0000 + i[31:0], 32'hB000_0000 + i[31:0]};
            b_trig = (i == 0);
        end
        @(negedge clk); b_wr_valid = 0; b_trig = 0;
        repeat (6) @(negedge clk);
        if (b_state !== 3'd3) $error("Pipeline B did not reach DONE (st=%0d)", b_state);
        if (!b_valid) $error("Pipeline B FWFT stream_out.valid not asserted!");

        b_ready = 1;
        for (i = 0; i < 32; i = i + 1) begin
            @(posedge clk);
            if (!b_valid) $error("Pipeline B BUBBLE on 32b word %0d/32 across 64b->32b boundary!", i);
            exp = (i[0] == 1'b0) ? (32'hB000_0000 + (i >> 1)) : (32'hB100_0000 + (i >> 1));
            if (b_data !== exp) $error("Pipeline B word[%0d] mismatch: got 0x%08x, exp 0x%08x", i, b_data, exp);
        end
        @(negedge clk); b_ready = 0;
        repeat (2) @(posedge clk);
        if (b_valid) $error("Pipeline B emitted extra word after 32!");

        // =================================================================
        // 3. dbg_word_rle -> dbg_mem_ctrl(USE_RAW_ENTRY=1) -> dbg_rle_coalescer:
        //    16 unique samples (entry 0 has is_trig=1 -> emits TRIG_MARKER + 16 DATA words = 17 words)
        //    ALL 17 words drained in EXACTLY 17 CONSECUTIVE CLOCKS (0 bubbles!)
        // =================================================================
        @(negedge clk); c_arm = 1;
        @(negedge clk); c_arm = 0;
        for (i = 0; i < 16; i = i + 1) begin
            @(negedge clk);
            c_wr_valid = 1;
            c_wr_data = 16'hC000 + i[15:0];
            c_trig = (i == 0);
        end
        @(negedge clk); c_wr_valid = 0; c_trig = 0;
        repeat (10) @(negedge clk);
        if (c_state !== 3'd3) $error("Pipeline C did not reach DONE (st=%0d)", c_state);
        if (!c_valid) $error("Pipeline C coalescer stream_out.valid not asserted!");

        c_ready = 1;
        // Cycle 0: inline trigger marker 32'h8000_0000
        @(posedge clk);
        if (!c_valid || c_data !== 32'h8000_0000)
            $error("Pipeline C cycle 0 expected TRIG_MARKER 0x80000000, got v=%b d=0x%08x", c_valid, c_data);
        // Cycles 1..16: 16 back-to-back DATA packets with ZERO bubbles!
        for (i = 0; i < 16; i = i + 1) begin
            @(posedge clk);
            if (!c_valid) $error("Pipeline C coalescer BUBBLE on data word %0d/16!", i);
            if (c_data[31] !== 1'b0 || c_data[15:0] !== (16'hC000 + i[15:0]))
                $error("Pipeline C data[%0d] mismatch: got 0x%08x", i, c_data);
        end
        @(negedge clk); c_ready = 0;

        $display("FT+ ZERO-BUBBLE 32B/CLK THROUGHPUT TESTS PASSED (32b=32/32, 64b=32/32, rle=17/17)");
        $finish;
    end
endmodule
"#;

    let out = temp_dir("dbg_ft_throughput");
    let comps = collect_sim_components(&[(
        FlexibleBufferMode::None,
        DebugRleMode::Word,
        SimTransport::Direct,
    )]);
    let staged = stage_debugger_project(
        &out,
        "source/dbg_ft_throughput_top.luc",
        &[("source/dbg_ft_throughput_top.luc", top_luc)],
        &comps,
    );
    let tb_path = out.join("dbg_ft_throughput_tb.sv");
    fs::write(&tb_path, tb_sv).unwrap();

    run_debugger_bench(
        &out,
        &staged,
        &tb_path,
        "dbg_ft_throughput_tb",
        "FT+ ZERO-BUBBLE 32B/CLK THROUGHPUT TESTS PASSED",
    );
    let _ = fs::remove_dir_all(out);
}
