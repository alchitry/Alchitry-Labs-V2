use std::fs;

use alchitry_boards::Board;
use alchitry_project::{DebugRleMode, DebuggerFeatures, DebuggerGeometry, FlexibleBufferMode};

use super::dbg_common::{
    SimTransport, collect_sim_components, encode_basic_trigger_bytes, encode_compactor_cfg_bytes,
    generate_composable_core_luc, generate_composable_core_luc_with_trig_expr,
    stage_debugger_project,
};
use super::{run_debugger_bench, temp_dir};

/// Regression tests for `dbg_word_rle` + `dbg_rle_coalescer` + `dbg_compactor`:
///   1. Minimum width `PROBE_WIDTH=2, TAG_WIDTH=4` (`RUN_BITS=2`) compiles & runs cleanly
///   2. Consecutive standalone RLE markers in `STATE_DONE` coalesce into ONE `RLE_LONG` packet
///   3. Trigger firing on a **duplicate** sample (same value as prior cycle) AND **after circular wrap**
///      preserves exact `WORD_RLE_TRIG_MARKER` (`32'h8000_0000`) immediately before the triggered DATA packet
///   4. Wide `DATA_WIDTH=48` (`> 24`, multi-word `EMIT_DATA_HDR` + 2 payload words) with inline trigger
#[test]
fn word_rle_coalescer_markers_inline_trigger_and_wrap_regressions() {
    let mut g2 = DebuggerGeometry::resolve(
        Board::Cu,
        2,
        None,
        16,
        16,
        FlexibleBufferMode::PowerOfTwo,
        DebugRleMode::Word,
    )
    .unwrap();
    g2.tag_width = 4;
    g2.ram_width = 6;

    let mut g8 = DebuggerGeometry::resolve(
        Board::Au,
        16,
        None,
        16,
        16,
        FlexibleBufferMode::None,
        DebugRleMode::Word,
    )
    .unwrap();
    g8.tag_width = 8;
    g8.ram_width = 24;

    let mut g48 = DebuggerGeometry::resolve(
        Board::Au,
        48,
        None,
        16,
        16,
        FlexibleBufferMode::None,
        DebugRleMode::Word,
    )
    .unwrap();
    g48.tag_width = 8;
    g48.ram_width = 56;

    let core2_luc = generate_composable_core_luc("core_w2_t4", &g2, 0x0002_0004, 0);
    let core8_luc = generate_composable_core_luc("core_w16_t8", &g8, 0x0016_0008, 0);
    let core48_luc = generate_composable_core_luc("core_w48_t8", &g48, 0x0048_0008, 0);

    let top_luc = r#"
module dbg_word_rle_regr_top (
    input clk,
    input rst,
    input data2[2],
    input data16[16],
    input data48[48],

    input req2_valid, input req2_write, input req2_addr[8], input req2_wdata[32],
    output s2_valid, output s2_data[32], input s2_ready,

    input req8_valid, input req8_write, input req8_addr[8], input req8_wdata[32],
    output resp8_valid, output resp8_rdata[32],
    output s8_valid, output s8_data[32], input s8_ready,

    input req48_valid, input req48_write, input req48_addr[8], input req48_wdata[32],
    output resp48_valid, output resp48_rdata[32],
    output s48_valid, output s48_data[32], input s48_ready,

    // Direct dbg_word_rle + dbg_mem_ctrl + dbg_rle_coalescer for exact duplicate-sample & wrap trigger tests
    input d_arm, input d_stop, input d_post[16],
    input d_valid, input d_data[16], input d_trig,
    output d_state[3], output d_wrapped,
    output sd_valid, output sd_data[32], input sd_ready
) {
    core_w2_t4  c2  (.clk(clk), .rst(rst))
    core_w16_t8 c8  (.clk(clk), .rst(rst))
    core_w48_t8 c48 (.clk(clk), .rst(rst))

    dbg_word_rle wrle_d (#DATA_WIDTH(16), #TAG_WIDTH(8), .clk(clk), .rst(rst))
    dbg_mem_ctrl mem_d  (#RAM_WIDTH(24), #RAM_DEPTH(16), #HYSTERESIS(4), #USE_RAW_ENTRY(1), .clk(clk), .rst(rst))
    dbg_rle_coalescer coal_d (#DATA_WIDTH(16), #TAG_WIDTH(8), .clk(clk), .rst(rst))

    always {
        c2.data = data2
        c2.reg_req.valid = req2_valid; c2.reg_req.write = req2_write
        c2.reg_req.addr = req2_addr;   c2.reg_req.wdata = req2_wdata
        c2.cfg_shift.en = 0; c2.cfg_shift.data = 0
        s2_valid = c2.stream_out.valid; s2_data = c2.stream_out.data
        c2.stream_ready = s2_ready

        c8.data = data16
        c8.reg_req.valid = req8_valid; c8.reg_req.write = req8_write
        c8.reg_req.addr = req8_addr;   c8.reg_req.wdata = req8_wdata
        resp8_valid = c8.reg_resp.valid; resp8_rdata = c8.reg_resp.rdata
        c8.cfg_shift.en = 0; c8.cfg_shift.data = 0
        s8_valid = c8.stream_out.valid; s8_data = c8.stream_out.data
        c8.stream_ready = s8_ready

        c48.data = data48
        c48.reg_req.valid = req48_valid; c48.reg_req.write = req48_write
        c48.reg_req.addr = req48_addr;   c48.reg_req.wdata = req48_wdata
        resp48_valid = c48.reg_resp.valid; resp48_rdata = c48.reg_resp.rdata
        c48.cfg_shift.en = 0; c48.cfg_shift.data = 0
        s48_valid = c48.stream_out.valid; s48_data = c48.stream_out.data
        c48.stream_ready = s48_ready

        wrle_d.clear = d_arm || d_stop
        wrle_d.rle_enable = 1
        wrle_d.streaming = 0
        wrle_d.in_valid = d_valid
        wrle_d.in_data = d_data
        wrle_d.in_trig = d_trig

        mem_d.arm_pulse = d_arm; mem_d.force_pulse = 0; mem_d.stop_pulse = d_stop
        mem_d.stream_mode = 0; mem_d.post_trigger_words = d_post
        mem_d.wr_valid = wrle_d.out_valid; mem_d.wr_data = wrle_d.out_word; mem_d.trigger_fire = wrle_d.out_trig
        mem_d.sample_in_valid = 0; mem_d.gap_pop = 0
        mem_d.stream_ready = 0; mem_d.raw_entry_ready = coal_d.entry_ready
        d_state = mem_d.fsm_state; d_wrapped = mem_d.wrapped

        coal_d.clear = d_arm || d_stop
        coal_d.mem_done = (mem_d.fsm_state == DbgDefs.STATE_DONE)
        coal_d.streaming = 0
        coal_d.mem_has_data = mem_d.has_data
        coal_d.rle_valid = wrle_d.out_valid
        coal_d.hb_tick = wrle_d.hb_tick
        coal_d.entry_valid = mem_d.raw_entry_valid
        coal_d.entry_data = mem_d.raw_entry_data
        coal_d.flags_in = c{mem_d.overflow_seen, mem_d.fsm_state}
        sd_valid = coal_d.stream_out.valid; sd_data = coal_d.stream_out.data
        coal_d.stream_ready = sd_ready
    }
}
"#;

    let tb_sv = r#"`timescale 1ns/1ps

module dbg_word_rle_regr_tb;
    logic clk = 1'b0, rst = 1'b1;
    logic [1:0] data2 = 2'b01;
    logic [15:0] data16 = 16'hCAFE;
    logic [47:0] data48 = 48'hAABB_CCDD_EEFF;

    logic req2_valid = 0, req2_write = 0, s2_ready = 0;
    logic [7:0] req2_addr = 0; logic [31:0] req2_wdata = 0, s2_data; logic s2_valid;

    logic req8_valid = 0, req8_write = 0, s8_ready = 0;
    logic [7:0] req8_addr = 0; logic [31:0] req8_wdata = 0, resp8_rdata, s8_data;
    logic resp8_valid, s8_valid;

    logic req48_valid = 0, req48_write = 0, s48_ready = 0;
    logic [7:0] req48_addr = 0; logic [31:0] req48_wdata = 0, resp48_rdata, s48_data;
    logic resp48_valid, s48_valid;

    logic d_arm = 0, d_stop = 0, d_valid = 0, d_trig = 0, sd_ready = 0;
    logic [15:0] d_post = 16'd0, d_data = 16'd0;
    logic [2:0] d_state; logic d_wrapped, sd_valid; logic [31:0] sd_data;

    always #5 clk = ~clk;

    dbg_word_rle_regr_top dut (.*);

    task automatic write8(input logic [7:0] addr, input logic [31:0] val);
        begin @(negedge clk); req8_valid = 1; req8_write = 1; req8_addr = addr; req8_wdata = val; @(negedge clk); req8_valid = 0; req8_write = 0; end
    endtask

    task automatic write48(input logic [7:0] addr, input logic [31:0] val);
        begin @(negedge clk); req48_valid = 1; req48_write = 1; req48_addr = addr; req48_wdata = val; @(negedge clk); req48_valid = 0; req48_write = 0; end
    endtask

    logic [31:0] out8 [0:31];  integer cnt8 = 0;
    logic [31:0] out48 [0:31]; integer cnt48 = 0;
    logic [31:0] outd [0:31];  integer cntd = 0;

    always @(posedge clk) begin
        if (!rst && s8_valid && s8_ready)   begin out8[cnt8]   <= s8_data;  cnt8  <= cnt8  + 1; end
        if (!rst && s48_valid && s48_ready) begin out48[cnt48] <= s48_data; cnt48 <= cnt48 + 1; end
        if (!rst && sd_valid && sd_ready)   begin outd[cntd]   <= sd_data;  cntd  <= cntd  + 1; end
    end

    integer i, found_dup_trig, found_wrap_trig, long_cnt;

    initial begin
        repeat (5) @(negedge clk);
        rst = 1'b0;
        repeat (5) @(negedge clk);

        // -----------------------------------------------------------------
        // 1. Consecutive RLE markers (TAG_WIDTH=8 -> RUN_BITS=6 -> 64-word markers)
        //    coalesce into ONE single RLE_LONG packet in STATE_DONE!
        //    Entry 0: DATA(0xCAFE, is_trig=1) -> TRIG_MARKER + DATA
        //    Entries 1..3: marker(64), marker(64), DATA(0x1234) -> ONE coalesced RLE_LONG + DATA!
        // -----------------------------------------------------------------
        data16 = 16'hCAFE;
        write8(8'h20, 32'd3);        // 3 post-trigger entries: 2 markers + 0x1234
        write8(8'h18, 32'h00000011); // ARM | RLE_ENABLE
        repeat (160) @(negedge clk); // >= 2 x 64-cycle markers
        data16 = 16'h1234;
        repeat (10) @(negedge clk);

        s8_ready = 1; repeat (20) @(negedge clk); s8_ready = 0;
        // Packets MUST be exactly 4: [TRIG_MARKER, DATA(0xCAFE), RLE_LONG(coalesced), DATA(0x1234)]
        if (cnt8 !== 4)
            $error("Consecutive RLE markers did not coalesce cleanly (got %0d packets, expected 4)", cnt8);
        if (out8[0] !== 32'h80000000 || out8[1][15:0] !== 16'hCAFE ||
            out8[2][31] !== 1'b1 || out8[2][30:0] < 31'd128 || out8[3][15:0] !== 16'h1234)
            $error("Coalesced stream mismatch: [0]=%08x [1]=%08x [2]=%08x [3]=%08x", out8[0], out8[1], out8[2], out8[3]);

        // -----------------------------------------------------------------
        // 2. Trigger firing on a DUPLICATE sample inside an active run!
        //    Send 0x7777 for 20 cycles, assert d_trig=1 on cycle 20 (STILL 0x7777!), then 0x8888.
        //    Verify: DATA(0x7777) + run, then TRIG_MARKER (0x8000_0000) + DATA(0x7777), then DATA(0x8888)!
        // -----------------------------------------------------------------
        d_post = 16'd1;
        @(negedge clk); d_arm = 1; @(negedge clk); d_arm = 0;
        for (i = 0; i < 20; i = i + 1) begin
            @(negedge clk); d_valid = 1; d_data = 16'h7777; d_trig = 0;
        end
        // Trigger fires on identical value 0x7777!
        @(negedge clk); d_valid = 1; d_data = 16'h7777; d_trig = 1;
        @(negedge clk); d_valid = 1; d_data = 16'h8888; d_trig = 0;
        @(negedge clk); d_valid = 0;
        repeat (10) @(negedge clk);
        if (d_state !== 3'd3) $error("Duplicate-sample trigger did not reach DONE (st=%0d)", d_state);

        sd_ready = 1; repeat (20) @(negedge clk); sd_ready = 0;
        found_dup_trig = 0;
        for (i = 0; i + 1 < cntd; i = i + 1) begin
            if (outd[i] == 32'h80000000 && outd[i+1][15:0] == 16'h7777) found_dup_trig = 1;
        end
        if (!found_dup_trig) $error("Missing TRIG_MARKER before duplicate triggered sample 0x7777!");

        // -----------------------------------------------------------------
        // 3. Inline trigger marker AFTER circular 16-entry BRAM wrap!
        //    Push 25 unique samples before triggering on sample 25 (0x9019), then 4 post-trigger samples!
        // -----------------------------------------------------------------
        cntd = 0;
        d_post = 16'd4;
        @(negedge clk); d_stop = 1; @(negedge clk); d_stop = 0;
        @(negedge clk); d_arm = 1;  @(negedge clk); d_arm = 0;
        for (i = 0; i < 30; i = i + 1) begin
            @(negedge clk);
            d_valid = 1;
            d_data = 16'h9000 + i[15:0];
            d_trig = (i == 25);
        end
        @(negedge clk); d_valid = 0; d_trig = 0;
        repeat (10) @(negedge clk);
        if (d_state !== 3'd3 || !d_wrapped) $error("Wrapped trigger test expected DONE+wrapped (st=%0d wrap=%b)", d_state, d_wrapped);

        sd_ready = 1; repeat (30) @(negedge clk); sd_ready = 0;
        found_wrap_trig = 0;
        for (i = 0; i + 1 < cntd; i = i + 1) begin
            if (outd[i] == 32'h80000000 && outd[i+1][15:0] == 16'h9019) found_wrap_trig = 1;
        end
        if (!found_wrap_trig) $error("Missing TRIG_MARKER before 0x9019 after circular BRAM wrap!");

        // -----------------------------------------------------------------
        // 4. Wide DATA_WIDTH=48 (> 24b: multi-word header + 2 payload words) + inline trigger!
        // -----------------------------------------------------------------
        data48 = 48'hAABB_CCDD_EEFF;
        write48(8'h20, 32'd1);        // 1 post-trigger entry
        write48(8'h18, 32'h00000011); // ARM | RLE_ENABLE
        repeat (10) @(negedge clk);
        data48 = 48'h1122_3344_5566;
        repeat (10) @(negedge clk);

        s48_ready = 1; repeat (20) @(negedge clk); s48_ready = 0;
        // Expected: [0]=TRIG_MARKER, [1]=HDR(inline_run=0), [2]=0xCCDD_EEFF, [3]=0x0000_AABB,
        //           [4]=HDR(inline_run>0), [5]=0x3344_5566, [6]=0x0000_1122
        if (cnt48 < 7) $error("Wide 48b Word-RLE expected >= 7 words, got %0d", cnt48);
        if (out48[0] !== 32'h80000000 || out48[1][31] !== 1'b0 ||
            out48[2] !== 32'hCCDDEEFF || out48[3] !== 32'h0000AABB)
            $error("Wide 48b Word-RLE packet 0 mismatch: %08x %08x %08x %08x", out48[0], out48[1], out48[2], out48[3]);
        long_cnt = out48[4][30:24];
        if (out48[4][31] !== 1'b0 || long_cnt == 0 ||
            out48[5] !== 32'h33445566 || out48[6] !== 32'h00001122)
            $error("Wide 48b Word-RLE packet 1 mismatch: hdr=%08x lo=%08x hi=%08x", out48[4], out48[5], out48[6]);

        $display("WORD RLE REGRESSIONS PASSED (coalesced=%0d, wide48=%0dw)", cnt8, cnt48);
        $finish;
    end
endmodule
"#;

    let out = temp_dir("dbg_word_rle_regr");
    let comps = collect_sim_components(&[(
        FlexibleBufferMode::PowerOfTwo,
        DebugRleMode::Word,
        SimTransport::Direct,
    )]);
    let staged = stage_debugger_project(
        &out,
        "source/dbg_word_rle_regr_top.luc",
        &[
            ("source/dbg_word_rle_regr_top.luc", top_luc),
            ("source/core_w2_t4.luc", &core2_luc),
            ("source/core_w16_t8.luc", &core8_luc),
            ("source/core_w48_t8.luc", &core48_luc),
        ],
        &comps,
    );
    let tb_path = out.join("dbg_word_rle_regr_tb.sv");
    fs::write(&tb_path, tb_sv).unwrap();

    run_debugger_bench(
        &out,
        &staged,
        &tb_path,
        "dbg_word_rle_regr_tb",
        "WORD RLE REGRESSIONS PASSED",
    );
    let _ = fs::remove_dir_all(out);
}

/// Regression tests for `dbg_delta_rle` + `dbg_byte_packer`:
///   1. Page rollover triggered by a standalone Long RLE (`tok_is_rle == 1`) on exact `PAGE_WORDS=8` boundary:
///      verifies Page 0 ends with `0xFF` padding on word 7, Page 1 byte 0 starts with `KEYFRAME_PREV` (`0xE2`) +
///      baseline + 4-byte Long RLE, AND the changed sample on the very next cycle is NOT dropped!
///   2. Trigger firing on a **duplicate** sample while idle -> `0xE1` inline trigger + `trig_wait_flush`
///      (64 idle cycles while `armed == 1`) flushes partial word with `0xFF` NOPs so `dbg_mem_ctrl` enters `STATE_POST_TRIGGER`!
///   3. Static signal during `STATE_POST_TRIGGER` -> 4,096-cycle `post_trigger` run cap emits Long RLEs so capture completes cleanly!
#[test]
fn byte_stream_page_rollover_keyframe_prev_trig_flush_and_post_trig_cap_regressions() {
    let top_luc = r#"
module dbg_byte_regr_top (
    input clk,
    input rst,

    // Part A: Direct dbg_delta_rle(16b) -> dbg_byte_packer(RAM_BYTES=4, PAGE_WORDS=8)
    input a_clear,
    input a_valid,
    input a_data[16],
    input a_trig,
    output a_word_valid,
    output a_word_data[32],

    // Part B: Full dbg_delta_rle -> dbg_byte_packer -> dbg_mem_ctrl for trig_wait_flush & post_trigger 4096-cycle cap
    input b_arm,
    input b_stop,
    input b_valid,
    input b_data[16],
    input b_trig,
    output b_state[3],
    output b_stream_valid,
    output b_stream_data[32],
    input b_stream_ready
) {
    dbg_delta_rle drle_a (#CAPTURE_WIDTH(16), #ENABLE_DELTA(1), .clk(clk), .rst(rst))
    dbg_byte_packer bp_a (#RAM_BYTES(4), #NUM_BYTES(2), #MAX_TOK_BYTES(4), #PAGED(1), #PAGE_WORDS(8), .clk(clk), .rst(rst))

    dbg_delta_rle drle_b (#CAPTURE_WIDTH(16), #ENABLE_DELTA(1), .clk(clk), .rst(rst))
    dbg_byte_packer bp_b (#RAM_BYTES(4), #NUM_BYTES(2), #MAX_TOK_BYTES(4), #PAGED(1), #PAGE_WORDS(8), .clk(clk), .rst(rst))
    dbg_mem_ctrl mem_b (#RAM_WIDTH(32), #RAM_DEPTH(32), #HYSTERESIS(8), #USE_RAW_ENTRY(0), .clk(clk), .rst(rst))

    always {
        drle_a.clear = a_clear
        drle_a.rle_enable = 1
        drle_a.streaming = 0
        drle_a.post_trigger = 0
        drle_a.k_active = 12d16
        drle_a.sample_valid = a_valid
        drle_a.sample_data = a_data
        drle_a.sample_trig = a_trig

        bp_a.clear = a_clear
        bp_a.armed = 0
        bp_a.flush_now = 0
        bp_a.active_bytes = drle_a.active_bytes
        bp_a.tok_valid = drle_a.tok_valid
        bp_a.tok_is_rle = drle_a.tok_is_rle
        bp_a.tok_bytes = drle_a.tok_bytes
        bp_a.tok_len = drle_a.tok_len
        bp_a.tok_trig = drle_a.tok_trig
        bp_a.tok_sample = drle_a.tok_sample
        a_word_valid = bp_a.word_valid
        a_word_data = bp_a.word_data

        drle_b.clear = b_arm || b_stop
        drle_b.rle_enable = 1
        drle_b.streaming = 0
        drle_b.post_trigger = (mem_b.fsm_state == DbgDefs.STATE_POST_TRIGGER)
        drle_b.k_active = 12d16
        drle_b.sample_valid = b_valid
        drle_b.sample_data = b_data
        drle_b.sample_trig = b_trig

        bp_b.clear = b_arm || b_stop
        bp_b.armed = (mem_b.fsm_state == DbgDefs.STATE_ARMED)
        bp_b.flush_now = drle_b.hb_tick
        bp_b.active_bytes = drle_b.active_bytes
        bp_b.tok_valid = drle_b.tok_valid
        bp_b.tok_is_rle = drle_b.tok_is_rle
        bp_b.tok_bytes = drle_b.tok_bytes
        bp_b.tok_len = drle_b.tok_len
        bp_b.tok_trig = drle_b.tok_trig
        bp_b.tok_sample = drle_b.tok_sample

        mem_b.arm_pulse = b_arm; mem_b.force_pulse = 0; mem_b.stop_pulse = b_stop
        mem_b.stream_mode = 0; mem_b.post_trigger_words = 16d2
        mem_b.wr_valid = bp_b.word_valid; mem_b.wr_data = bp_b.word_data; mem_b.trigger_fire = bp_b.word_trig
        mem_b.sample_in_valid = 0; mem_b.gap_pop = 0
        mem_b.stream_ready = b_stream_ready; mem_b.raw_entry_ready = 0
        b_state = mem_b.fsm_state
        b_stream_valid = mem_b.stream_out.valid
        b_stream_data = mem_b.stream_out.data
    }
}
"#;

    let tb_sv = r#"`timescale 1ns/1ps

module dbg_byte_regr_tb;
    logic clk = 1'b0, rst = 1'b1;

    logic a_clear = 0, a_valid = 0, a_trig = 0;
    logic [15:0] a_data = 16'd0;
    logic a_word_valid; logic [31:0] a_word_data;

    logic b_arm = 0, b_stop = 0, b_valid = 0, b_trig = 0, b_stream_ready = 0;
    logic [15:0] b_data = 16'd0;
    logic [2:0] b_state;
    logic b_stream_valid; logic [31:0] b_stream_data;

    always #5 clk = ~clk;

    dbg_byte_regr_top dut (.*);

    logic [31:0] a_words [0:31];
    integer a_cnt = 0;
    logic [7:0] a_bytes [0:127];

    logic [31:0] b_words [0:31];
    integer b_cnt = 0;
    logic [7:0] b_bytes [0:127];

    always @(posedge clk) begin
        if (!rst && a_word_valid) begin
            a_words[a_cnt] <= a_word_data;
            a_cnt <= a_cnt + 1;
        end
        if (!rst && b_stream_valid && b_stream_ready) begin
            b_words[b_cnt] <= b_stream_data;
            b_cnt <= b_cnt + 1;
        end
    end

    task automatic push_a(input logic [15:0] val);
        begin
            @(negedge clk);
            a_valid = 1'b1;
            a_data = val;
            a_trig = 1'b0;
        end
    endtask

    integer i, r, found_e1_in_b;

    initial begin
        repeat (5) @(negedge clk);
        rst = 1'b0;
        repeat (2) @(negedge clk);

        // =================================================================
        // PART A: Force a 4-byte Long RLE to trigger page rollover at byte 30 of a 32-byte page!
        //   Page 0 capacity = PAGE_WORDS(8) * RAM_BYTES(4) = 32 bytes.
        //   - Sample 0 (0x1100): Keyframe 0xE0 + 2B = 3 bytes (total 3)
        //   - Samples 1..9 (both bytes change each cycle -> 9 x 3B Full = 27 bytes -> total 30 bytes! 2 bytes left!)
        //   - 200 repeats of Sample 9 (0xAA99) -> 4-byte Long RLE (> 2 bytes left!) -> ROLLOVER!
        //     * Page 0 bytes [30..31] MUST be padded with 0xFF, 0xFF (word 7)
        //     * Page 1 byte [32] MUST start with 0xE2 (KEYFRAME_PREV) + 0x99 + 0xAA + 4B Long RLE (7 bytes!)
        //   - Immediately followed by Sample 10 (0xBB11) on the VERY NEXT CYCLE!
        //     * Page 1 byte [39..41] MUST be 0xD0, 0x11, 0xBB (NOT dropped!)
        //   - Follow with 8 more changing samples to flush Page 1 words cleanly.
        // =================================================================
        push_a(16'h1100);
        push_a(16'h2211);
        push_a(16'h3322);
        push_a(16'h4433);
        push_a(16'h5544);
        push_a(16'h6655);
        push_a(16'h7766);
        push_a(16'h8877);
        push_a(16'h9988);
        push_a(16'hAA99); // fills page 0 to exactly 30 bytes!
        for (r = 0; r < 200; r = r + 1) begin
            push_a(16'hAA99);
        end
        // Changed sample triggers emission of 4B Long RLE (rollover!) followed immediately by 0xBB11!
        push_a(16'hBB11);
        push_a(16'hCC22);
        push_a(16'hDD33);
        push_a(16'hEE44);
        push_a(16'hFF55);
        push_a(16'h1266);
        push_a(16'h2377);
        push_a(16'h3488);
        @(negedge clk);
        a_valid = 1'b0;
        repeat (10) @(negedge clk);

        if (a_cnt < 12) $error("Part A expected >= 12 packed 32b words, got %0d", a_cnt);
        for (i = 0; i < a_cnt; i = i + 1) begin
            a_bytes[i*4 + 0] = a_words[i][7:0];
            a_bytes[i*4 + 1] = a_words[i][15:8];
            a_bytes[i*4 + 2] = a_words[i][23:16];
            a_bytes[i*4 + 3] = a_words[i][31:24];
        end

        // Verify Page 0 ends at bytes 30..31 with 0xFF, 0xFF
        if (a_bytes[30] !== 8'hFF || a_bytes[31] !== 8'hFF)
            $error("Part A Page 0 tail not padded with 0xFF: bytes[30..31]=%02x %02x", a_bytes[30], a_bytes[31]);

        // Verify Page 1 starts at byte 32 with KEYFRAME_PREV (0xE2) + baseline 0xAA99 + Long RLE (10xx_xxxx)
        if (a_bytes[32] !== 8'hE2 || a_bytes[33] !== 8'h99 || a_bytes[34] !== 8'hAA || a_bytes[35][7:6] !== 2'b10)
            $error("Part A Page 1 KEYFRAME_PREV+LongRLE mismatch: %02x %02x %02x %02x",
                a_bytes[32], a_bytes[33], a_bytes[34], a_bytes[35]);

        // Verify 0xBB11 arrived intact right after the 7-byte Page 1 prefix at bytes [39..41] (`0xD0, 0x11, 0xBB`)!
        if (a_bytes[39] !== 8'hD0 || a_bytes[40] !== 8'h11 || a_bytes[41] !== 8'hBB)
            $error("Part A sample following KEYFRAME_PREV rollover corrupted: bytes[39..41]=%02x %02x %02x",
                a_bytes[39], a_bytes[40], a_bytes[41]);

        // =================================================================
        // PART B: trig_wait_flush (64 idle cycles while armed) + 4,096-cycle post_trigger run cap!
        //   1. Arm mem_b with post_trigger_words = 2.
        //   2. Send 1 initial sample 0x4242 -> parked in acc (3 bytes < 4 -> 0 BRAM words emitted yet!).
        //   3. Trigger on a DUPLICATE 0x4242 (emits 0xE1 + 0xD0 + 2B -> fills 1 word + 3 bytes left in acc)
        //      OR better: trigger on sample 0 (0x4242) so trig_pending=1 is parked inside acc with fill=4?
        //      Wait: with 1-byte active or sample 0 triggered: 0xE1 + 0xE0 + 2B = 4 bytes (already flushes!).
        //      To test trig_wait_flush with partial acc (< 4 bytes):
        //      - Sample 0: 0x4242 (non-triggered) -> 0xE0, 0x42, 0x42 (fill = 3)
        //      - Sample 1: 0x4243 (triggered! Sparse-Byte Delta: 0xE1, 0xC1, 0x43 -> 3 bytes!)
        //        Wait: 3 + 3 = 6 -> emits word 0 (4B) with word_trig=1! That triggers immediately!
        //      - To park trig_pending=1 inside acc with fill < 4:
        //        Send Sample 0 (0x4242 -> 3B) + Sample 1 (0x4243 -> delta 2B -> emit word 0, fill=1) +
        //        Sample 2 (0x4244, TRIGGERED! -> 0xE1, 0xC1, 0x44 = 3B? 1+3=4 -> flushes!)
        //        Send Sample 0 (0x4242 -> 3B) + Sample 1 (0x4243 -> 2B, emit, fill=1) + Sample 2 (0x4244 -> 2B, fill=3) +
        //        Sample 3 (0x4245 -> 2B, emit, fill=1) ... Wait: fill=0 + 3B = 3 < 4!!
        //        HOW to get fill == 0 before trigger:
        //        Sample 0 (0x1100 -> 3B) + Sample 1 (0x1101 -> 2B, emit, fill=1) + Sample 2 (0x2233 -> 3B, emit, fill=0!)
        //        THEN Sample 3 (0x2234, TRIGGERED! -> 0xE1 + 0xC1 + 0x34 = 3 bytes -> fill=3 < 4, trig_pending=1!)
        //        THEN keep 0x2234 STATIC FOREVER!
        //        - Within 70 cycles: trig_wait_flush MUST fire and emit `{0xFF, 0x34, 0xC1, 0xE1}` with word_trig=1,
        //          moving mem_b into STATE_POST_TRIGGER!
        //        - Within ~8,500 cycles: 4,096-cycle post_trigger run cap emits 2 x 4-byte Long RLEs,
        //          finishing post_trigger_words = 2 and moving mem_b to STATE_DONE!
        // =================================================================
        @(negedge clk); b_arm = 1; @(negedge clk); b_arm = 0;
        @(negedge clk); b_valid = 1; b_data = 16'h1100; b_trig = 0; // 3B (fill=3)
        @(negedge clk); b_valid = 1; b_data = 16'h1101; b_trig = 0; // +2B -> emit 4B, fill=1
        @(negedge clk); b_valid = 1; b_data = 16'h2233; b_trig = 0; // +3B -> emit 4B, fill=0!
        @(negedge clk); b_valid = 1; b_data = 16'h2234; b_trig = 1; // +3B (0xE1,0xC1,0x34) -> fill=3, trig_pending=1!

        // Hold 0x2234 completely static!
        for (i = 0; i < 100; i = i + 1) begin
            @(negedge clk); b_valid = 1; b_data = 16'h2234; b_trig = 0;
        end
        if (b_state !== 3'd2)
            $error("Part B trig_wait_flush failed to move static signal into STATE_POST_TRIGGER (st=%0d)", b_state);

        // Keep 0x2234 static for 9,000 more cycles so 4,096-cycle post_trigger cap completes 2 post-trigger words!
        for (i = 0; i < 9000; i = i + 1) begin
            @(negedge clk); b_valid = 1; b_data = 16'h2234; b_trig = 0;
        end
        @(negedge clk); b_valid = 0;
        repeat (10) @(negedge clk);

        if (b_state !== 3'd3)
            $error("Part B post_trigger 4096-cycle run cap failed to finish static capture (st=%0d)", b_state);

        b_stream_ready = 1; repeat (20) @(negedge clk); b_stream_ready = 0;
        if (b_cnt < 5) $error("Part B expected >= 5 BRAM words, got %0d", b_cnt);
        for (i = 0; i < b_cnt; i = i + 1) begin
            b_bytes[i*4 + 0] = b_words[i][7:0];
            b_bytes[i*4 + 1] = b_words[i][15:8];
            b_bytes[i*4 + 2] = b_words[i][23:16];
            b_bytes[i*4 + 3] = b_words[i][31:24];
        end
        // Word 2 (bytes 8..11) MUST be the trig_wait_flush padded word: `0xE1, 0xC1, 0x34, 0xFF`!
        found_e1_in_b = (b_bytes[8] == 8'hE1 && b_bytes[9] == 8'hC1 && b_bytes[10] == 8'h34 && b_bytes[11] == 8'hFF);
        if (!found_e1_in_b)
            $error("Part B trig_wait_flush word mismatch at bytes[8..11]: %02x %02x %02x %02x",
                b_bytes[8], b_bytes[9], b_bytes[10], b_bytes[11]);

        $display("BYTE STREAM REGRESSIONS PASSED (partA=%0dw, partB=%0dw)", a_cnt, b_cnt);
        $finish;
    end
endmodule
"#;

    let out = temp_dir("dbg_byte_stream_regr");
    let comps = collect_sim_components(&[(
        FlexibleBufferMode::None,
        DebugRleMode::Byte,
        SimTransport::Direct,
    )]);
    let staged = stage_debugger_project(
        &out,
        "source/dbg_byte_regr_top.luc",
        &[("source/dbg_byte_regr_top.luc", top_luc)],
        &comps,
    );
    let tb_path = out.join("dbg_byte_regr_tb.sv");
    fs::write(&tb_path, tb_sv).unwrap();

    run_debugger_bench(
        &out,
        &staged,
        &tb_path,
        "dbg_byte_regr_tb",
        "BYTE STREAM REGRESSIONS PASSED",
    );
    let _ = fs::remove_dir_all(out);
}

/// End-to-end RTL verification of front-end streaming pause + exact cycle-accurate
/// gap event queue (`REG_GAP_INFO` / `REG_GAP_DELTA` / `REG_GAP_LEN`) across all 4
/// datapath topologies:
///   1. `(None, Off)` raw uncompressed (including 2 consecutive overflow gaps in one stream)
///   2. `(PowerOfTwo, Off)` 2-lane packed (`k=8` into `CW=16`) across a gap
///   3. `(None, Word)` Word-RLE with bursts + steady runs across a gap (0 dropped runs)
///   4. `(ByteExact, Byte)` Sparse-Byte Delta + paged byte-packer (`PAGE_WORDS=16`) across a gap
///      (0 mid-token corruption, exact cycle-for-cycle resume alignment)
#[test]
fn streaming_overflow_exact_cycle_alignment_across_modes_simulation() {
    let g_raw = DebuggerGeometry::resolve(
        Board::Au,
        16,
        None,
        64,
        0,
        FlexibleBufferMode::None,
        DebugRleMode::Off,
    )
    .unwrap();
    let g_pow2 = DebuggerGeometry::resolve(
        Board::Au,
        16,
        Some(16),
        64,
        0,
        FlexibleBufferMode::PowerOfTwo,
        DebugRleMode::Off,
    )
    .unwrap();
    let g_wrle = DebuggerGeometry::resolve(
        Board::Au,
        16,
        None,
        64,
        0,
        FlexibleBufferMode::None,
        DebugRleMode::Word,
    )
    .unwrap();
    let g_brle = DebuggerGeometry::resolve(
        Board::Au,
        16,
        Some(16),
        64,
        16,
        FlexibleBufferMode::ByteExact,
        DebugRleMode::Byte,
    )
    .unwrap();

    let raw_luc = generate_composable_core_luc("core_gap_raw", &g_raw, 0x1001, 0x2001);
    let pow2_luc = generate_composable_core_luc("core_gap_pow2", &g_pow2, 0x1002, 0x2002);
    let wrle_luc = generate_composable_core_luc("core_gap_wrle", &g_wrle, 0x1003, 0x2003);
    let brle_luc = generate_composable_core_luc("core_gap_brle", &g_brle, 0x1004, 0x2004);

    let mut enable_pow2 = [false; 16];
    for b in enable_pow2.iter_mut().take(8) {
        *b = true;
    }
    let cfg_pow2 = encode_compactor_cfg_bytes(&[0u8; 16], &enable_pow2);
    let cfg_pow2_sv = cfg_pow2
        .iter()
        .map(|b| format!("        shift_p2(8'h{b:02X});\n"))
        .collect::<String>();

    let enable_brle = [true; 16];
    let cfg_brle = encode_compactor_cfg_bytes(&[0u8; 16], &enable_brle);
    let cfg_brle_sv = cfg_brle
        .iter()
        .map(|b| format!("        shift_br(8'h{b:02X});\n"))
        .collect::<String>();

    let top_luc = r#"
module dbg_stream_gap_top (
    input clk,
    input rst,

    input raw_data[16],
    input r_req_valid, input r_req_write, input r_req_addr[8], input r_req_wdata[32],
    output r_resp_valid, output r_resp_rdata[32],
    output r_s_valid, output r_s_data[32], output r_s_flags[4], input r_s_ready,

    input p2_data[16],
    input p2_req_valid, input p2_req_write, input p2_req_addr[8], input p2_req_wdata[32],
    output p2_resp_valid, output p2_resp_rdata[32],
    input p2_cfg_en, input p2_cfg_data[8],
    output p2_s_valid, output p2_s_data[32], output p2_s_flags[4], input p2_s_ready,

    input wr_data[16],
    input wr_req_valid, input wr_req_write, input wr_req_addr[8], input wr_req_wdata[32],
    output wr_resp_valid, output wr_resp_rdata[32],
    output wr_s_valid, output wr_s_data[32], output wr_s_flags[4], input wr_s_ready,

    input br_data[16],
    input br_req_valid, input br_req_write, input br_req_addr[8], input br_req_wdata[32],
    output br_resp_valid, output br_resp_rdata[32],
    input br_cfg_en, input br_cfg_data[8],
    output br_s_valid, output br_s_data[32], output br_s_flags[4], input br_s_ready
) {
    core_gap_raw  c_raw  (.clk(clk), .rst(rst))
    core_gap_pow2 c_pow2 (.clk(clk), .rst(rst))
    core_gap_wrle c_wrle (.clk(clk), .rst(rst))
    core_gap_brle c_brle (.clk(clk), .rst(rst))

    always {
        c_raw.data = raw_data
        c_raw.reg_req.valid = r_req_valid; c_raw.reg_req.write = r_req_write
        c_raw.reg_req.addr = r_req_addr;   c_raw.reg_req.wdata = r_req_wdata
        r_resp_valid = c_raw.reg_resp.valid; r_resp_rdata = c_raw.reg_resp.rdata
        c_raw.cfg_shift.en = 0; c_raw.cfg_shift.data = 0
        r_s_valid = c_raw.stream_out.valid; r_s_data = c_raw.stream_out.data; r_s_flags = c_raw.stream_out.flags
        c_raw.stream_ready = r_s_ready

        c_pow2.data = p2_data
        c_pow2.reg_req.valid = p2_req_valid; c_pow2.reg_req.write = p2_req_write
        c_pow2.reg_req.addr = p2_req_addr;   c_pow2.reg_req.wdata = p2_req_wdata
        p2_resp_valid = c_pow2.reg_resp.valid; p2_resp_rdata = c_pow2.reg_resp.rdata
        c_pow2.cfg_shift.en = p2_cfg_en; c_pow2.cfg_shift.data = p2_cfg_data
        p2_s_valid = c_pow2.stream_out.valid; p2_s_data = c_pow2.stream_out.data; p2_s_flags = c_pow2.stream_out.flags
        c_pow2.stream_ready = p2_s_ready

        c_wrle.data = wr_data
        c_wrle.reg_req.valid = wr_req_valid; c_wrle.reg_req.write = wr_req_write
        c_wrle.reg_req.addr = wr_req_addr;   c_wrle.reg_req.wdata = wr_req_wdata
        wr_resp_valid = c_wrle.reg_resp.valid; wr_resp_rdata = c_wrle.reg_resp.rdata
        c_wrle.cfg_shift.en = 0; c_wrle.cfg_shift.data = 0
        wr_s_valid = c_wrle.stream_out.valid; wr_s_data = c_wrle.stream_out.data; wr_s_flags = c_wrle.stream_out.flags
        c_wrle.stream_ready = wr_s_ready

        c_brle.data = br_data
        c_brle.reg_req.valid = br_req_valid; c_brle.reg_req.write = br_req_write
        c_brle.reg_req.addr = br_req_addr;   c_brle.reg_req.wdata = br_req_wdata
        br_resp_valid = c_brle.reg_resp.valid; br_resp_rdata = c_brle.reg_resp.rdata
        c_brle.cfg_shift.en = br_cfg_en; c_brle.cfg_shift.data = br_cfg_data
        br_s_valid = c_brle.stream_out.valid; br_s_data = c_brle.stream_out.data; br_s_flags = c_brle.stream_out.flags
        c_brle.stream_ready = br_s_ready
    }
}
"#;

    let tb_sv = format!(
        r#"`timescale 1ns/1ps

module dbg_stream_gap_tb;
    logic clk = 1'b0, rst = 1'b1;
    always #5 clk = ~clk;

    logic [15:0] raw_data = 16'd0;
    logic r_req_valid = 0, r_req_write = 0, r_s_ready = 0;
    logic [7:0] r_req_addr = 0;
    logic [31:0] r_req_wdata = 0, r_resp_rdata, r_s_data;
    logic r_resp_valid, r_s_valid;
    logic [3:0] r_s_flags;

    logic [15:0] p2_data = 16'd0;
    logic p2_req_valid = 0, p2_req_write = 0, p2_cfg_en = 0, p2_s_ready = 0;
    logic [7:0] p2_req_addr = 0, p2_cfg_data = 0;
    logic [31:0] p2_req_wdata = 0, p2_resp_rdata, p2_s_data;
    logic p2_resp_valid, p2_s_valid;
    logic [3:0] p2_s_flags;

    logic [15:0] wr_data = 16'd0;
    logic wr_req_valid = 0, wr_req_write = 0, wr_s_ready = 0;
    logic [7:0] wr_req_addr = 0;
    logic [31:0] wr_req_wdata = 0, wr_resp_rdata, wr_s_data;
    logic wr_resp_valid, wr_s_valid;
    logic [3:0] wr_s_flags;

    logic [15:0] br_data = 16'd0;
    logic br_req_valid = 0, br_req_write = 0, br_cfg_en = 0, br_s_ready = 0;
    logic [7:0] br_req_addr = 0, br_cfg_data = 0;
    logic [31:0] br_req_wdata = 0, br_resp_rdata, br_s_data;
    logic br_resp_valid, br_s_valid;
    logic [3:0] br_s_flags;

    dbg_stream_gap_top dut (.*);

    // Free-running monotonic counters for cycle-exact stimulus tracking
    logic raw_run = 0, p2_run = 0, wr_run = 0, br_run = 0;
    logic wr_hold = 0, br_hold = 0;
    logic [15:0] wr_trace [0:1023];
    logic [15:0] br_trace [0:1023];
    integer wr_cyc = 0, br_cyc = 0;

    always @(posedge clk) begin
        if (rst) begin
            raw_data <= 16'd0;
            p2_data  <= 16'd0;
            wr_data  <= 16'h0100;
            br_data  <= 16'hA500;
            wr_cyc   <= 0;
            br_cyc   <= 0;
        end else begin
            if (raw_run) raw_data <= raw_data + 16'd1;
            if (p2_run)  p2_data  <= p2_data + 16'd1;
            if (wr_run) begin
                if (wr_cyc < 1024) wr_trace[wr_cyc] <= wr_data;
                wr_cyc <= wr_cyc + 1;
                if (!wr_hold) wr_data <= wr_data + 16'd1;
            end
            if (br_run) begin
                if (br_cyc < 1024) br_trace[br_cyc] <= br_data;
                br_cyc <= br_cyc + 1;
                if (!br_hold) br_data <= {{8'hA5, br_data[7:0] + 8'd1}};
            end
        end
    end

    task automatic write_r(input logic [7:0] a, input logic [31:0] d);
        begin
            @(negedge clk); r_req_valid = 1; r_req_write = 1; r_req_addr = a; r_req_wdata = d;
            @(negedge clk); r_req_valid = 0; r_req_write = 0;
        end
    endtask
    task automatic read_r(input logic [7:0] a, output logic [31:0] d);
        begin
            @(negedge clk); r_req_valid = 1; r_req_write = 0; r_req_addr = a;
            @(negedge clk); r_req_valid = 0;
            while (!r_resp_valid) @(negedge clk);
            d = r_resp_rdata;
        end
    endtask

    task automatic write_p2(input logic [7:0] a, input logic [31:0] d);
        begin
            @(negedge clk); p2_req_valid = 1; p2_req_write = 1; p2_req_addr = a; p2_req_wdata = d;
            @(negedge clk); p2_req_valid = 0; p2_req_write = 0;
        end
    endtask
    task automatic read_p2(input logic [7:0] a, output logic [31:0] d);
        begin
            @(negedge clk); p2_req_valid = 1; p2_req_write = 0; p2_req_addr = a;
            @(negedge clk); p2_req_valid = 0;
            while (!p2_resp_valid) @(negedge clk);
            d = p2_resp_rdata;
        end
    endtask
    task automatic shift_p2(input logic [7:0] b);
        begin
            @(negedge clk); p2_cfg_en = 1; p2_cfg_data = b;
            @(negedge clk); p2_cfg_en = 0;
        end
    endtask

    task automatic write_wr(input logic [7:0] a, input logic [31:0] d);
        begin
            @(negedge clk); wr_req_valid = 1; wr_req_write = 1; wr_req_addr = a; wr_req_wdata = d;
            @(negedge clk); wr_req_valid = 0; wr_req_write = 0;
        end
    endtask
    task automatic read_wr(input logic [7:0] a, output logic [31:0] d);
        begin
            @(negedge clk); wr_req_valid = 1; wr_req_write = 0; wr_req_addr = a;
            @(negedge clk); wr_req_valid = 0;
            while (!wr_resp_valid) @(negedge clk);
            d = wr_resp_rdata;
        end
    endtask

    task automatic write_br(input logic [7:0] a, input logic [31:0] d);
        begin
            @(negedge clk); br_req_valid = 1; br_req_write = 1; br_req_addr = a; br_req_wdata = d;
            @(negedge clk); br_req_valid = 0; br_req_write = 0;
        end
    endtask
    task automatic read_br(input logic [7:0] a, output logic [31:0] d);
        begin
            @(negedge clk); br_req_valid = 1; br_req_write = 0; br_req_addr = a;
            @(negedge clk); br_req_valid = 0;
            while (!br_resp_valid) @(negedge clk);
            d = br_resp_rdata;
        end
    endtask
    task automatic shift_br(input logic [7:0] b);
        begin
            @(negedge clk); br_cfg_en = 1; br_cfg_data = b;
            @(negedge clk); br_cfg_en = 0;
        end
    endtask

    logic [31:0] words [0:511];
    logic [7:0]  bytes [0:2047];
    logic [31:0] gap_info, g_d1, g_l1, g_d2, g_l2, dropped;
    integer wcnt, i, j, idx, bcnt, dec_idx, wall_cyc, base_val, expected_val, prev_val;
    integer r_cnt, got_sample;
    logic [7:0] op, m4, d0, d1;
    logic [15:0] cur_s;

    initial begin
        repeat (5) @(posedge clk);
        rst = 1'b0;
        repeat (3) @(posedge clk);

        // =================================================================
        // 1. (None, Off): 2 consecutive overflow gaps in one stream
        // =================================================================
        raw_run = 1;
        write_r(8'h18, 32'h00000009); // ARM | STREAM_MODE
        // Fill past PAUSE_HIGH_WATER=48 without draining -> gap 1 active
        repeat (85) @(posedge clk);
        // Drain 20 words -> FIFO drops below RESUME_LOW_WATER=44 -> commits gap 1 & resumes!
        wcnt = 0;
        for (i = 0; i < 20; i = i + 1) begin
            @(negedge clk);
            r_s_ready = 1;
            if (r_s_valid) begin words[wcnt] = r_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        @(negedge clk); r_s_ready = 0;
        // Let FIFO fill past 48 a second time -> gap 2 active!
        repeat (75) @(posedge clk);
        // Drain continuously for 90 cycles so gap 2 commits, resumed samples enter, and stream drains
        for (i = 0; i < 90; i = i + 1) begin
            @(negedge clk);
            r_s_ready = 1;
            if (r_s_valid && wcnt < 512) begin words[wcnt] = r_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        @(negedge clk); r_s_ready = 0;
        write_r(8'h18, 32'h00000004); // STOP
        repeat (8) @(posedge clk);

        read_r(8'h40, gap_info);
        if (gap_info[15:0] != 16'd2 || gap_info[16] !== 1'b1)
            $error("(None,Off) expected 2 pending gap pairs with front_valid=1, got info=0x%08x", gap_info);
        read_r(8'h44, g_d1);
        read_r(8'h48, g_l1);
        repeat (6) @(posedge clk);
        read_r(8'h40, gap_info);
        if (gap_info[15:0] != 16'd1 || gap_info[16] !== 1'b1)
            $error("(None,Off) expected 1 remaining gap pair, got info=0x%08x", gap_info);
        read_r(8'h44, g_d2);
        read_r(8'h48, g_l2);
        repeat (6) @(posedge clk);
        read_r(8'h40, gap_info);
        if (gap_info[15:0] != 16'd0)
            $error("(None,Off) expected 0 remaining gap pairs, got info=0x%08x", gap_info);
        read_r(8'h3C, dropped);
        if (g_l1 == 0 || g_l2 == 0 || dropped != (g_l1 + g_l2))
            $error("(None,Off) dropped mismatch: dropped=%0d g_l1=%0d g_l2=%0d", dropped, g_l1, g_l2);
        if (wcnt <= (g_d1 + g_d2 + 10))
            $error("(None,Off) expected post-gap-2 samples (wcnt=%0d d1=%0d d2=%0d)", wcnt, g_d1, g_d2);

        base_val = words[0][15:0];
        for (i = 0; i < wcnt; i = i + 1) begin
            wall_cyc = i;
            if (i >= g_d1) wall_cyc = wall_cyc + g_l1;
            if (i >= (g_d1 + g_d2)) wall_cyc = wall_cyc + g_l2;
            expected_val = (base_val + wall_cyc) & 16'hFFFF;
            if (words[i][15:0] !== expected_val[15:0])
                $error("(None,Off) cycle alignment mismatch at idx=%0d (wall=%0d): got=0x%04x exp=0x%04x (d1=%0d l1=%0d d2=%0d l2=%0d)",
                    i, wall_cyc, words[i][15:0], expected_val[15:0], g_d1, g_l1, g_d2, g_l2);
        end
        raw_run = 0;

        // =================================================================
        // 2. (PowerOfTwo, Off): k=8 (2 samples/word) exact cycle alignment
        // =================================================================
{cfg_pow2_sv}
        write_p2(8'h1C, (32'd3 << 12) | 32'd8); // k=8, log2_k=3 (2 lanes/word)
        p2_run = 1;
        write_p2(8'h18, 32'h00000009); // ARM | STREAM_MODE
        // 48 BRAM words = 96 samples -> wait 145 cycles to overflow & drop cleanly
        repeat (145) @(posedge clk);
        wcnt = 0;
        for (i = 0; i < 120; i = i + 1) begin
            @(negedge clk);
            p2_s_ready = 1;
            if (p2_s_valid && wcnt < 512) begin words[wcnt] = p2_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        @(negedge clk); p2_s_ready = 0;
        write_p2(8'h18, 32'h00000004); // STOP
        repeat (8) @(posedge clk);

        read_p2(8'h40, gap_info);
        if (gap_info[15:0] != 16'd1 || gap_info[16] !== 1'b1)
            $error("(Pow2,Off) expected 1 gap pair, got info=0x%08x", gap_info);
        read_p2(8'h44, g_d1);
        read_p2(8'h48, g_l1);
        read_p2(8'h3C, dropped);
        if (g_l1 == 0 || dropped != g_l1)
            $error("(Pow2,Off) dropped mismatch: dropped=%0d g_l1=%0d", dropped, g_l1);
        if (wcnt * 2 <= g_d1 + 10)
            $error("(Pow2,Off) expected post-gap samples (samples=%0d d1=%0d)", wcnt * 2, g_d1);

        base_val = words[0][7:0];
        for (i = 0; i < wcnt; i = i + 1) begin
            for (j = 0; j < 2; j = j + 1) begin
                idx = i * 2 + j;
                wall_cyc = idx + ((idx >= g_d1) ? g_l1 : 0);
                expected_val = (base_val + wall_cyc) & 8'hFF;
                got_sample = (j == 0) ? words[i][7:0] : words[i][15:8];
                if (got_sample !== expected_val)
                    $error("(Pow2,Off) mismatch at sample=%0d (wall=%0d): got=0x%02x exp=0x%02x (d1=%0d l1=%0d)",
                        idx, wall_cyc, got_sample, expected_val, g_d1, g_l1);
            end
        end
        p2_run = 0;

        // =================================================================
        // 3. (None, Word): Word-RLE with bursts + steady runs across a gap
        // =================================================================
        wr_hold = 0;
        wr_run = 1;
        write_wr(8'h18, 32'h00000019); // ARM | STREAM_MODE | RLE_ENABLE
        // Burst changing values -> fills FIFO past 48 -> pauses & drops ~35 cycles
        repeat (90) @(posedge clk);
        // Drain 20 words so FIFO resumes; immediately hold steady for 25 cycles (RLE run!), then resume counting
        wcnt = 0;
        for (i = 0; i < 15; i = i + 1) begin
            @(negedge clk);
            wr_s_ready = 1;
            if (wr_s_valid && wcnt < 512) begin words[wcnt] = wr_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        wr_hold = 1;
        for (i = 0; i < 25; i = i + 1) begin
            @(negedge clk);
            wr_s_ready = 1;
            if (wr_s_valid && wcnt < 512) begin words[wcnt] = wr_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        wr_hold = 0;
        for (i = 0; i < 65; i = i + 1) begin
            @(negedge clk);
            wr_s_ready = 1;
            if (wr_s_valid && wcnt < 512) begin words[wcnt] = wr_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        @(negedge clk); wr_s_ready = 0;
        write_wr(8'h18, 32'h00000004); // STOP
        repeat (8) @(posedge clk);

        read_wr(8'h40, gap_info);
        if (gap_info[15:0] != 16'd1 || gap_info[16] !== 1'b1)
            $error("(None,Word) expected 1 gap pair, got info=0x%08x", gap_info);
        read_wr(8'h44, g_d1);
        read_wr(8'h48, g_l1);
        read_wr(8'h3C, dropped);
        if (g_l1 == 0 || dropped != g_l1)
            $error("(None,Word) dropped mismatch: dropped=%0d g_l1=%0d", dropped, g_l1);

        // Locate initial wr_trace offset matching words[0][15:0], then decode EVERY Word-RLE packet
        // across the gap and assert bit-exact alignment against wr_trace[base_val + wall_cyc]!
        base_val = -1;
        for (i = 0; i < 20; i = i + 1) begin
            if (base_val < 0 && wr_trace[i] == words[0][15:0]) base_val = i;
        end
        if (base_val < 0) $error("(None,Word) failed to anchor words[0]=0x%04x in wr_trace", words[0][15:0]);

        dec_idx = 0;
        prev_val = 0;
        for (i = 0; i < wcnt; i = i + 1) begin
            if (words[i][31]) begin
                r_cnt = words[i][30:0];
                for (j = 0; j < r_cnt; j = j + 1) begin
                    wall_cyc = dec_idx + ((dec_idx >= g_d1) ? g_l1 : 0);
                    if (prev_val[15:0] !== wr_trace[base_val + wall_cyc])
                        $error("(None,Word) RLE_LONG mismatch at dec=%0d wall=%0d: got=0x%04x exp=0x%04x",
                            dec_idx, wall_cyc, prev_val[15:0], wr_trace[base_val + wall_cyc]);
                    dec_idx = dec_idx + 1;
                end
            end else begin
                r_cnt = words[i][30:24];
                for (j = 0; j < r_cnt; j = j + 1) begin
                    wall_cyc = dec_idx + ((dec_idx >= g_d1) ? g_l1 : 0);
                    if (prev_val[15:0] !== wr_trace[base_val + wall_cyc])
                        $error("(None,Word) inline-run mismatch at dec=%0d wall=%0d: got=0x%04x exp=0x%04x",
                            dec_idx, wall_cyc, prev_val[15:0], wr_trace[base_val + wall_cyc]);
                    dec_idx = dec_idx + 1;
                end
                wall_cyc = dec_idx + ((dec_idx >= g_d1) ? g_l1 : 0);
                if (words[i][15:0] !== wr_trace[base_val + wall_cyc])
                    $error("(None,Word) DATA mismatch at dec=%0d wall=%0d: got=0x%04x exp=0x%04x (d1=%0d l1=%0d)",
                        dec_idx, wall_cyc, words[i][15:0], wr_trace[base_val + wall_cyc], g_d1, g_l1);
                prev_val = words[i][15:0];
                dec_idx = dec_idx + 1;
            end
        end
        if (dec_idx <= g_d1 + 25)
            $error("(None,Word) expected >=25 post-gap decoded cycles including RLE run (dec=%0d d1=%0d)", dec_idx, g_d1);
        wr_run = 0;

        // =================================================================
        // 4. (ByteExact, Byte): Sparse-Byte Delta + paged byte_packer across a gap
        // =================================================================
{cfg_brle_sv}
        write_br(8'h1C, 32'd16); // k=16 (active_bytes=2, low byte deltas every cycle = 2B/sample)
        br_hold = 0;
        br_run = 1;
        write_br(8'h18, 32'h00000019); // ARM | STREAM_MODE | RLE_ENABLE
        // 48 BRAM words (192B) ~ 95 delta samples -> wait 145 cycles to overflow & drop cleanly
        repeat (145) @(posedge clk);
        // Drain enough words (HYSTERESIS=16 -> below 32) to resume, then hold 20 cycles (Short RLE) + delta burst
        wcnt = 0;
        for (i = 0; i < 30; i = i + 1) begin
            @(negedge clk);
            br_s_ready = 1;
            if (br_s_valid && wcnt < 512) begin words[wcnt] = br_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        br_hold = 1;
        for (i = 0; i < 20; i = i + 1) begin
            @(negedge clk);
            br_s_ready = 1;
            if (br_s_valid && wcnt < 512) begin words[wcnt] = br_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        br_hold = 0;
        for (i = 0; i < 90; i = i + 1) begin
            @(negedge clk);
            br_s_ready = 1;
            if (br_s_valid && wcnt < 512) begin words[wcnt] = br_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        @(negedge clk); br_s_ready = 0;
        write_br(8'h18, 32'h00000004); // STOP
        repeat (8) @(posedge clk);

        read_br(8'h40, gap_info);
        if (gap_info[15:0] != 16'd1 || gap_info[16] !== 1'b1)
            $error("(ByteExact,Byte) expected 1 gap pair, got info=0x%08x", gap_info);
        read_br(8'h44, g_d1);
        read_br(8'h48, g_l1);
        read_br(8'h3C, dropped);
        if (g_l1 == 0 || dropped != g_l1)
            $error("(ByteExact,Byte) dropped mismatch: dropped=%0d g_l1=%0d", dropped, g_l1);

        bcnt = wcnt * 4;
        for (i = 0; i < wcnt; i = i + 1) begin
            bytes[i*4 + 0] = words[i][7:0];
            bytes[i*4 + 1] = words[i][15:8];
            bytes[i*4 + 2] = words[i][23:16];
            bytes[i*4 + 3] = words[i][31:24];
        end
        if (bytes[0] !== 8'hE0)
            $error("(ByteExact,Byte) expected leading 0xE0 keyframe, got 0x%02x", bytes[0]);

        base_val = -1;
        cur_s = {{bytes[2], bytes[1]}};
        for (i = 0; i < 20; i = i + 1) begin
            if (base_val < 0 && br_trace[i] == cur_s) base_val = i;
        end
        if (base_val < 0) $error("(ByteExact,Byte) failed to anchor keyframe 0x%04x in br_trace", cur_s);

        dec_idx = 0;
        cur_s = 16'h0000;
        i = 0;
        while (i < bcnt) begin
            op = bytes[i];
            if (op == 8'hFF) begin
                i = i + 1;
            end else if (op == 8'hE0 || op == 8'hD0) begin
                if (i + 3 > bcnt) begin
                    i = bcnt;
                end else begin
                    cur_s = {{bytes[i+2], bytes[i+1]}};
                    i = i + 3;
                    wall_cyc = dec_idx + ((dec_idx >= g_d1) ? g_l1 : 0);
                    if (cur_s !== br_trace[base_val + wall_cyc])
                        $error("(ByteExact,Byte) FULL/KF mismatch at dec=%0d wall=%0d: got=0x%04x exp=0x%04x",
                            dec_idx, wall_cyc, cur_s, br_trace[base_val + wall_cyc]);
                    dec_idx = dec_idx + 1;
                end
            end else if (op == 8'hE2) begin
                if (i + 3 > bcnt) begin
                    i = bcnt;
                end else begin
                    cur_s = {{bytes[i+2], bytes[i+1]}};
                    i = i + 3;
                end
            end else if (op[7] == 1'b0) begin
                r_cnt = op[6:0] + 1;
                i = i + 1;
                for (j = 0; j < r_cnt; j = j + 1) begin
                    wall_cyc = dec_idx + ((dec_idx >= g_d1) ? g_l1 : 0);
                    if (cur_s !== br_trace[base_val + wall_cyc])
                        $error("(ByteExact,Byte) ShortRLE mismatch at dec=%0d wall=%0d: got=0x%04x exp=0x%04x",
                            dec_idx, wall_cyc, cur_s, br_trace[base_val + wall_cyc]);
                    dec_idx = dec_idx + 1;
                end
            end else if (op[7:4] == 4'hC) begin
                m4 = op[3:0];
                if (m4 == 4'h1) begin
                    if (i + 2 > bcnt) begin
                        i = bcnt;
                    end else begin
                        d0 = bytes[i+1];
                        cur_s = {{cur_s[15:8], d0}};
                        i = i + 2;
                        wall_cyc = dec_idx + ((dec_idx >= g_d1) ? g_l1 : 0);
                        if (cur_s !== br_trace[base_val + wall_cyc])
                            $error("(ByteExact,Byte) DELTA mismatch at dec=%0d wall=%0d: got=0x%04x exp=0x%04x (d1=%0d l1=%0d)",
                                dec_idx, wall_cyc, cur_s, br_trace[base_val + wall_cyc], g_d1, g_l1);
                        dec_idx = dec_idx + 1;
                    end
                end else if (m4 == 4'h2) begin
                    if (i + 2 > bcnt) begin
                        i = bcnt;
                    end else begin
                        d1 = bytes[i+1];
                        cur_s = {{d1, cur_s[7:0]}};
                        i = i + 2;
                        wall_cyc = dec_idx + ((dec_idx >= g_d1) ? g_l1 : 0);
                        if (cur_s !== br_trace[base_val + wall_cyc])
                            $error("(ByteExact,Byte) DELTA mismatch at dec=%0d wall=%0d: got=0x%04x exp=0x%04x (d1=%0d l1=%0d)",
                                dec_idx, wall_cyc, cur_s, br_trace[base_val + wall_cyc], g_d1, g_l1);
                        dec_idx = dec_idx + 1;
                    end
                end else begin
                    $error("(ByteExact,Byte) unexpected delta mask 0x%02x at byte %0d (corrupt token!)", op, i);
                    i = bcnt;
                end
            end else begin
                $error("(ByteExact,Byte) unexpected opcode 0x%02x at byte %0d (corrupt stream after overflow!)", op, i);
                i = bcnt;
            end
        end
        if (dec_idx <= g_d1 + 25)
            $error("(ByteExact,Byte) expected >=25 post-gap decoded cycles (dec=%0d d1=%0d)", dec_idx, g_d1);
        br_run = 0;

        $display("STREAMING GAP ALIGNMENT PASSED (all 4 topologies cycle-exact)");
        $finish;
    end
endmodule
"#
    );

    let out = temp_dir("dbg_stream_gap_align");
    let comps = collect_sim_components(&[
        (
            FlexibleBufferMode::None,
            DebugRleMode::Off,
            SimTransport::Direct,
        ),
        (
            FlexibleBufferMode::PowerOfTwo,
            DebugRleMode::Off,
            SimTransport::Direct,
        ),
        (
            FlexibleBufferMode::None,
            DebugRleMode::Word,
            SimTransport::Direct,
        ),
        (
            FlexibleBufferMode::ByteExact,
            DebugRleMode::Byte,
            SimTransport::Direct,
        ),
    ]);
    let staged = stage_debugger_project(
        &out,
        "source/dbg_stream_gap_top.luc",
        &[
            ("source/dbg_stream_gap_top.luc", top_luc),
            ("source/core_gap_raw.luc", &raw_luc),
            ("source/core_gap_pow2.luc", &pow2_luc),
            ("source/core_gap_wrle.luc", &wrle_luc),
            ("source/core_gap_brle.luc", &brle_luc),
        ],
        &comps,
    );
    let tb_path = out.join("dbg_stream_gap_tb.sv");
    fs::write(&tb_path, tb_sv).unwrap();

    run_debugger_bench(
        &out,
        &staged,
        &tb_path,
        "dbg_stream_gap_tb",
        "STREAMING GAP ALIGNMENT PASSED",
    );
    let _ = fs::remove_dir_all(out);
}

/// End-to-end RTL verification of:
///   1. Minimal lean core (`ENABLE_STREAMING=0`, `ENABLE_DECIMATION=0`, `ENABLE_HOLDOFF=0`) with
///      non-contiguous partial trigger subset (`PW=14`, `TW=6` on `data[13:8]`, non-triggerable `data[7:0]`):
///      verifies Discovery ROM `REG_GEOMETRY`/`REG_CAPS`, disabled registers/features ignored cleanly,
///      exact trigger firing on 1st match without holdoff/decim, and cycle-aligned capture of non-triggerable bits.
///   2. Partial trigger subset with `dbg_compactor` (`PW=16`, `TW=4` on `data[15:12]`, `k=8` active `data[7:0]`):
///      verifies daisy-chained config loading `host -> compactor(16b) -> trigger(4b)` and triggering on a
///      signal excluded from capture while capturing packed 2-lane non-triggerable data.
///   3. Zero-trigger bypass (`TW=0`, `dbg_trigger_basic` omitted completely) for both `(None, Off)` and
///      `(PowerOfTwo, Off)` (compactor-only config shift): verifies `FORCE_TRIGGER` capture & readout.
#[test]
fn lean_feature_gates_and_per_signal_trigger_subset_simulation() {
    let g_lean = DebuggerGeometry::resolve_with_options(
        Board::Cu,
        14,
        6,
        None,
        32,
        0,
        FlexibleBufferMode::None,
        DebugRleMode::Off,
        DebuggerFeatures::minimal(),
    )
    .unwrap();
    let g_comp = DebuggerGeometry::resolve_with_options(
        Board::Au,
        16,
        4,
        Some(16),
        32,
        0,
        FlexibleBufferMode::PowerOfTwo,
        DebugRleMode::Off,
        DebuggerFeatures::minimal(),
    )
    .unwrap();
    let g_zraw = DebuggerGeometry::resolve_with_options(
        Board::Cu,
        16,
        0,
        None,
        32,
        0,
        FlexibleBufferMode::None,
        DebugRleMode::Off,
        DebuggerFeatures::minimal(),
    )
    .unwrap();
    let g_zpow2 = DebuggerGeometry::resolve_with_options(
        Board::Au,
        16,
        0,
        Some(16),
        32,
        0,
        FlexibleBufferMode::PowerOfTwo,
        DebugRleMode::Off,
        DebuggerFeatures::minimal(),
    )
    .unwrap();

    let lean_luc = generate_composable_core_luc_with_trig_expr(
        "core_lean_part",
        &g_lean,
        0xCAFE_0001,
        0x0000_0001,
        Some("c{data[13:12], data[11:8]}"),
    );
    let comp_luc = generate_composable_core_luc_with_trig_expr(
        "core_comp_part",
        &g_comp,
        0xCAFE_0002,
        0x0000_0002,
        Some("data[15:12]"),
    );
    let zraw_luc = generate_composable_core_luc("core_zero_raw", &g_zraw, 0xCAFE_0003, 0x0000_0003);
    let zpow2_luc =
        generate_composable_core_luc("core_zero_pow2", &g_zpow2, 0xCAFE_0004, 0x0000_0004);

    // Core 1 trigger config: 6 trigger bits -> bit 2 (data[10]) = TRIG_RISE (3)
    let cfg_lean = encode_basic_trigger_bytes(&[0, 0, 3, 0, 0, 0]);
    assert_eq!(cfg_lean.len(), 3);
    let cfg_lean_sv = cfg_lean
        .iter()
        .map(|b| format!("        shift_l(8'h{b:02X});\n"))
        .collect::<String>();

    // Core 2 daisy-chain config: 4 trigger bits (bit 0 = data[12] TRIG_RISE) + 16b compactor mask (low 8b enabled)
    let mut mask_lo8 = [false; 16];
    for b in mask_lo8.iter_mut().take(8) {
        *b = true;
    }
    let cfg_comp = encode_compactor_cfg_bytes(&[3, 0, 0, 0], &mask_lo8);
    assert_eq!(cfg_comp.len(), 9); // 2 trig bytes + 7 compactor bytes (49 bits)
    let cfg_comp_sv = cfg_comp
        .iter()
        .map(|b| format!("        shift_c(8'h{b:02X});\n"))
        .collect::<String>();

    // Core 4 compactor-only config: 0 trigger bytes + 7 compactor bytes
    let cfg_zpow2 = encode_compactor_cfg_bytes(&[], &mask_lo8);
    assert_eq!(cfg_zpow2.len(), 7);
    let cfg_zpow2_sv = cfg_zpow2
        .iter()
        .map(|b| format!("        shift_zp(8'h{b:02X});\n"))
        .collect::<String>();

    let top_luc = r#"
module dbg_lean_trig_top (
    input clk,
    input rst,

    input l_data[14],
    input l_req_valid, input l_req_write, input l_req_addr[8], input l_req_wdata[32],
    output l_resp_valid, output l_resp_rdata[32],
    input l_cfg_en, input l_cfg_data[8],
    output l_s_valid, output l_s_data[32], input l_s_ready,

    input c_data[16],
    input c_req_valid, input c_req_write, input c_req_addr[8], input c_req_wdata[32],
    output c_resp_valid, output c_resp_rdata[32],
    input c_cfg_en, input c_cfg_data[8],
    output c_s_valid, output c_s_data[32], input c_s_ready,

    input zr_data[16],
    input zr_req_valid, input zr_req_write, input zr_req_addr[8], input zr_req_wdata[32],
    output zr_resp_valid, output zr_resp_rdata[32],
    output zr_s_valid, output zr_s_data[32], input zr_s_ready,

    input zp_data[16],
    input zp_req_valid, input zp_req_write, input zp_req_addr[8], input zp_req_wdata[32],
    output zp_resp_valid, output zp_resp_rdata[32],
    input zp_cfg_en, input zp_cfg_data[8],
    output zp_s_valid, output zp_s_data[32], input zp_s_ready
) {
    core_lean_part c_lean (.clk(clk), .rst(rst))
    core_comp_part c_comp (.clk(clk), .rst(rst))
    core_zero_raw  c_zraw (.clk(clk), .rst(rst))
    core_zero_pow2 c_zpow (.clk(clk), .rst(rst))

    always {
        c_lean.data = l_data
        c_lean.reg_req.valid = l_req_valid; c_lean.reg_req.write = l_req_write
        c_lean.reg_req.addr = l_req_addr;   c_lean.reg_req.wdata = l_req_wdata
        l_resp_valid = c_lean.reg_resp.valid; l_resp_rdata = c_lean.reg_resp.rdata
        c_lean.cfg_shift.en = l_cfg_en; c_lean.cfg_shift.data = l_cfg_data
        l_s_valid = c_lean.stream_out.valid; l_s_data = c_lean.stream_out.data
        c_lean.stream_ready = l_s_ready

        c_comp.data = c_data
        c_comp.reg_req.valid = c_req_valid; c_comp.reg_req.write = c_req_write
        c_comp.reg_req.addr = c_req_addr;   c_comp.reg_req.wdata = c_req_wdata
        c_resp_valid = c_comp.reg_resp.valid; c_resp_rdata = c_comp.reg_resp.rdata
        c_comp.cfg_shift.en = c_cfg_en; c_comp.cfg_shift.data = c_cfg_data
        c_s_valid = c_comp.stream_out.valid; c_s_data = c_comp.stream_out.data
        c_comp.stream_ready = c_s_ready

        c_zraw.data = zr_data
        c_zraw.reg_req.valid = zr_req_valid; c_zraw.reg_req.write = zr_req_write
        c_zraw.reg_req.addr = zr_req_addr;   c_zraw.reg_req.wdata = zr_req_wdata
        zr_resp_valid = c_zraw.reg_resp.valid; zr_resp_rdata = c_zraw.reg_resp.rdata
        c_zraw.cfg_shift.en = 0; c_zraw.cfg_shift.data = 0
        zr_s_valid = c_zraw.stream_out.valid; zr_s_data = c_zraw.stream_out.data
        c_zraw.stream_ready = zr_s_ready

        c_zpow.data = zp_data
        c_zpow.reg_req.valid = zp_req_valid; c_zpow.reg_req.write = zp_req_write
        c_zpow.reg_req.addr = zp_req_addr;   c_zpow.reg_req.wdata = zp_req_wdata
        zp_resp_valid = c_zpow.reg_resp.valid; zp_resp_rdata = c_zpow.reg_resp.rdata
        c_zpow.cfg_shift.en = zp_cfg_en; c_zpow.cfg_shift.data = zp_cfg_data
        zp_s_valid = c_zpow.stream_out.valid; zp_s_data = c_zpow.stream_out.data
        c_zpow.stream_ready = zp_s_ready
    }
}
"#;

    let lean_caps = g_lean.capabilities;
    let tb_sv = format!(
        r#"`timescale 1ns/1ps

module dbg_lean_trig_tb;
    logic clk = 1'b0, rst = 1'b1;
    always #5 clk = ~clk;

    logic [13:0] l_data = 14'd0;
    logic l_req_valid = 0, l_req_write = 0, l_cfg_en = 0, l_s_ready = 0;
    logic [7:0] l_req_addr = 0, l_cfg_data = 0;
    logic [31:0] l_req_wdata = 0, l_resp_rdata, l_s_data;
    logic l_resp_valid, l_s_valid;

    logic [15:0] c_data = 16'd0;
    logic c_req_valid = 0, c_req_write = 0, c_cfg_en = 0, c_s_ready = 0;
    logic [7:0] c_req_addr = 0, c_cfg_data = 0;
    logic [31:0] c_req_wdata = 0, c_resp_rdata, c_s_data;
    logic c_resp_valid, c_s_valid;

    logic [15:0] zr_data = 16'd0;
    logic zr_req_valid = 0, zr_req_write = 0, zr_s_ready = 0;
    logic [7:0] zr_req_addr = 0;
    logic [31:0] zr_req_wdata = 0, zr_resp_rdata, zr_s_data;
    logic zr_resp_valid, zr_s_valid;

    logic [15:0] zp_data = 16'd0;
    logic zp_req_valid = 0, zp_req_write = 0, zp_cfg_en = 0, zp_s_ready = 0;
    logic [7:0] zp_req_addr = 0, zp_cfg_data = 0;
    logic [31:0] zp_req_wdata = 0, zp_resp_rdata, zp_s_data;
    logic zp_resp_valid, zp_s_valid;

    dbg_lean_trig_top dut (.*);

    logic l_run = 0, c_run = 0, zr_run = 0, zp_run = 0;
    logic [7:0] l_cnt = 0, c_cnt = 0, zp_cnt = 0;
    logic [15:0] zr_cnt = 0;

    always @(posedge clk) begin
        if (rst) begin
            l_cnt <= 8'd0;
            l_data <= 14'd0;
            c_cnt <= 8'd0;
            c_data <= 16'd0;
            zr_cnt <= 16'd0;
            zr_data <= 16'd0;
            zp_cnt <= 8'd0;
            zp_data <= 16'd0;
        end else begin
            if (l_run) begin
                l_cnt <= l_cnt + 8'd1;
                // Low 8b (non-triggerable) = l_cnt; upper 6b (triggerable) = l_cnt[5:0]; bit 10 = l_cnt[2] rises at l_cnt==4
                l_data <= {{l_cnt[5:0], l_cnt}};
            end
            if (c_run) begin
                c_cnt <= c_cnt + 8'd1;
                // Low 8b (captured via compactor, non-triggerable) = c_cnt; bit 12 (triggerable, excluded from capture) rises at c_cnt==20
                c_data <= {{3'b0, (c_cnt >= 8'd20), 4'b0, c_cnt}};
            end
            if (zr_run) begin
                zr_cnt <= zr_cnt + 16'd1;
                zr_data <= 16'hA000 | zr_cnt;
            end
            if (zp_run) begin
                zp_cnt <= zp_cnt + 8'd1;
                zp_data <= {{8'h55, zp_cnt}};
            end
        end
    end

    task automatic write_l(input logic [7:0] a, input logic [31:0] d);
        begin @(negedge clk); l_req_valid = 1; l_req_write = 1; l_req_addr = a; l_req_wdata = d; @(negedge clk); l_req_valid = 0; l_req_write = 0; end
    endtask
    task automatic read_l(input logic [7:0] a, output logic [31:0] d);
        begin @(negedge clk); l_req_valid = 1; l_req_write = 0; l_req_addr = a; @(negedge clk); l_req_valid = 0; while (!l_resp_valid) @(negedge clk); d = l_resp_rdata; end
    endtask
    task automatic shift_l(input logic [7:0] b);
        begin @(negedge clk); l_cfg_en = 1; l_cfg_data = b; @(negedge clk); l_cfg_en = 0; end
    endtask

    task automatic write_c(input logic [7:0] a, input logic [31:0] d);
        begin @(negedge clk); c_req_valid = 1; c_req_write = 1; c_req_addr = a; c_req_wdata = d; @(negedge clk); c_req_valid = 0; c_req_write = 0; end
    endtask
    task automatic read_c(input logic [7:0] a, output logic [31:0] d);
        begin @(negedge clk); c_req_valid = 1; c_req_write = 0; c_req_addr = a; @(negedge clk); c_req_valid = 0; while (!c_resp_valid) @(negedge clk); d = c_resp_rdata; end
    endtask
    task automatic shift_c(input logic [7:0] b);
        begin @(negedge clk); c_cfg_en = 1; c_cfg_data = b; @(negedge clk); c_cfg_en = 0; end
    endtask

    task automatic write_zr(input logic [7:0] a, input logic [31:0] d);
        begin @(negedge clk); zr_req_valid = 1; zr_req_write = 1; zr_req_addr = a; zr_req_wdata = d; @(negedge clk); zr_req_valid = 0; zr_req_write = 0; end
    endtask
    task automatic read_zr(input logic [7:0] a, output logic [31:0] d);
        begin @(negedge clk); zr_req_valid = 1; zr_req_write = 0; zr_req_addr = a; @(negedge clk); zr_req_valid = 0; while (!zr_resp_valid) @(negedge clk); d = zr_resp_rdata; end
    endtask

    task automatic write_zp(input logic [7:0] a, input logic [31:0] d);
        begin @(negedge clk); zp_req_valid = 1; zp_req_write = 1; zp_req_addr = a; zp_req_wdata = d; @(negedge clk); zp_req_valid = 0; zp_req_write = 0; end
    endtask
    task automatic read_zp(input logic [7:0] a, output logic [31:0] d);
        begin @(negedge clk); zp_req_valid = 1; zp_req_write = 0; zp_req_addr = a; @(negedge clk); zp_req_valid = 0; while (!zp_resp_valid) @(negedge clk); d = zp_resp_rdata; end
    endtask
    task automatic shift_zp(input logic [7:0] b);
        begin @(negedge clk); zp_cfg_en = 1; zp_cfg_data = b; @(negedge clk); zp_cfg_en = 0; end
    endtask

    logic [31:0] v, st;
    logic [31:0] words [0:63];
    integer wcnt, i, trig_idx, found;

    initial begin
        repeat (5) @(posedge clk);
        rst = 1'b0;
        repeat (3) @(posedge clk);

        // =================================================================
        // 1. Lean minimal core (None, Off, PW=14, TW=6, no stream/decim/holdoff)
        // =================================================================
        read_l(8'h0C, v);
        if (v !== {{2'b00, 10'd6, 10'd14, 10'd14}})
            $error("lean GEOMETRY mismatch: 0x%08x", v);
        read_l(8'h14, v);
        if (v !== 32'h{lean_caps:08X})
            $error("lean CAPS mismatch: 0x%08x", v);

        // Disabled registers must ignore writes and read 0
        write_l(8'h24, 32'd7); // REG_DECIM_CFG ignored
        read_l(8'h24, v);
        if (v !== 32'd0) $error("lean DECIM_CFG should read 0, got 0x%08x", v);
        write_l(8'h20, (32'd5 << 16) | 32'd4); // holdoff=5 ignored, post_trig=4 kept
        read_l(8'h20, v);
        if (v !== 32'h00000004) $error("lean TRIG_CFG holdoff should read 0, got 0x%08x", v);
        read_l(8'h3C, v);
        if (v !== 32'd0) $error("lean DROPPED_TOTAL should read 0, got 0x%08x", v);
        read_l(8'h40, v);
        if (v !== 32'd0) $error("lean GAP_INFO should read 0, got 0x%08x", v);

{cfg_lean_sv}
        // Attempt ARM | STREAM_MODE -> must enter STATE_ARMED (1), NOT STATE_STREAMING (4)!
        write_l(8'h18, 32'h00000009);
        repeat (2) @(posedge clk);
        read_l(8'h28, st);
        if (st[2:0] !== 3'd1)
            $error("lean ARM|STREAM_MODE must enter STATE_ARMED(1), got state=%0d", st[2:0]);

        l_run = 1;
        repeat (40) @(posedge clk);
        l_run = 0;

        read_l(8'h28, st);
        if (st[2:0] !== 3'd3)
            $error("lean core did not reach STATE_DONE on partial trigger, state=%0d", st[2:0]);

        wcnt = 0;
        for (i = 0; i < 40; i = i + 1) begin
            @(negedge clk);
            l_s_ready = 1;
            if (l_s_valid && wcnt < 64) begin words[wcnt] = l_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        @(negedge clk); l_s_ready = 0;

        // Verify trigger fired on 1st rising edge of data[10] (l_cnt == 4) + 4 post-trigger samples (5,6,7,8),
        // with non-triggerable low byte data[7:0] exact and zero upper padding bits!
        if (wcnt < 6) $error("lean expected >=6 captured words, got %0d", wcnt);
        if (words[wcnt - 1][7:0] !== 8'd8 || words[wcnt - 1][13:8] !== 6'd8)
            $error("lean last word expected 0x0808 (4 post after trig at 4), got 0x%08x (wcnt=%0d)", words[wcnt - 1], wcnt);
        if (words[wcnt - 5][7:0] !== 8'd4 || words[wcnt - 5][13:8] !== 6'd4)
            $error("lean trigger sample expected 0x0404, got 0x%08x", words[wcnt - 5]);
        for (i = 0; i < wcnt; i = i + 1) begin
            if (words[i][31:14] !== 18'd0)
                $error("lean upper zero-extension corrupted at %0d: 0x%08x", i, words[i]);
            if (i > 0 && words[i][7:0] !== ((words[i - 1][7:0] + 8'd1) & 8'hFF) && words[i - 1][7:0] != 8'd0)
                $error("lean non-triggerable byte discontinuity at %0d: prev=0x%02x cur=0x%02x", i, words[i-1][7:0], words[i][7:0]);
        end

        // =================================================================
        // 2. Partial trigger + compactor (Pow2, Off, PW=16, TW=4, k=8)
        // =================================================================
        read_c(8'h0C, v);
        if (v !== {{2'b00, 10'd4, 10'd16, 10'd16}})
            $error("comp_part GEOMETRY mismatch: 0x%08x", v);
{cfg_comp_sv}
        write_c(8'h1C, (32'd3 << 12) | 32'd8); // k=8, log2_k=3 (2 lanes/word)
        write_c(8'h20, 32'd3); // 3 post-trigger packed words (6 post samples)
        write_c(8'h18, 32'h00000001); // ARM
        repeat (3) @(posedge clk);
        c_run = 1;
        repeat (60) @(posedge clk);
        c_run = 0;

        read_c(8'h28, st);
        if (st[2:0] !== 3'd3)
            $error("comp_part did not reach STATE_DONE, state=%0d", st[2:0]);
        wcnt = 0;
        for (i = 0; i < 40; i = i + 1) begin
            @(negedge clk);
            c_s_ready = 1;
            if (c_s_valid && wcnt < 64) begin words[wcnt] = c_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        @(negedge clk); c_s_ready = 0;
        found = 0;
        for (i = 0; i < wcnt; i = i + 1) begin
            if (words[i][7:0] == 8'd20 || words[i][15:8] == 8'd20) found = 1;
            if (words[i][15:8] !== ((words[i][7:0] + 8'd1) & 8'hFF) && words[i][7:0] != 8'd0)
                $error("comp_part lane mismatch at %0d: 0x%04x", i, words[i][15:0]);
        end
        if (!found) $error("comp_part capture missing trigger cycle c_cnt=20 (wcnt=%0d)", wcnt);
        if (words[wcnt - 1][15:8] < 8'd25 || words[wcnt - 1][15:8] > 8'd28)
            $error("comp_part unexpected final lane after 3 post words: 0x%04x", words[wcnt - 1][15:0]);

        // =================================================================
        // 3. Zero-trigger bypass (None, Off, PW=16, TW=0): FORCE_TRIGGER
        // =================================================================
        read_zr(8'h0C, v);
        if (v !== {{2'b00, 10'd0, 10'd16, 10'd16}})
            $error("zraw GEOMETRY mismatch: 0x%08x", v);
        write_zr(8'h20, 32'd6); // 6 post-trigger words
        write_zr(8'h18, 32'h00000001); // ARM (0 config bytes needed!)
        zr_run = 1;
        repeat (12) @(posedge clk);
        write_zr(8'h18, 32'h00000002); // FORCE_TRIGGER
        repeat (16) @(posedge clk);
        zr_run = 0;

        read_zr(8'h28, st);
        if (st[2:0] !== 3'd3)
            $error("zraw did not reach STATE_DONE after FORCE_TRIGGER, state=%0d", st[2:0]);
        wcnt = 0;
        for (i = 0; i < 40; i = i + 1) begin
            @(negedge clk);
            zr_s_ready = 1;
            if (zr_s_valid && wcnt < 64) begin words[wcnt] = zr_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        @(negedge clk); zr_s_ready = 0;
        if (wcnt < 10) $error("zraw expected >=10 words, got %0d", wcnt);
        for (i = 1; i < wcnt; i = i + 1) begin
            if (words[i][15:0] !== (words[i - 1][15:0] + 16'd1) && words[i - 1][15:0] != 16'd0)
                $error("zraw non-monotonic at %0d: prev=0x%04x cur=0x%04x", i, words[i-1][15:0], words[i][15:0]);
        end

        // =================================================================
        // 4. Zero-trigger bypass + compactor (Pow2, Off, PW=16, TW=0, k=8)
        // =================================================================
        read_zp(8'h0C, v);
        if (v !== {{2'b00, 10'd0, 10'd16, 10'd16}})
            $error("zpow2 GEOMETRY mismatch: 0x%08x", v);
{cfg_zpow2_sv}
        write_zp(8'h1C, (32'd3 << 12) | 32'd8); // k=8, log2_k=3 (2 lanes/word)
        write_zp(8'h20, 32'd4); // 4 post-trigger packed words
        write_zp(8'h18, 32'h00000001); // ARM
        zp_run = 1;
        repeat (16) @(posedge clk);
        write_zp(8'h18, 32'h00000002); // FORCE_TRIGGER
        repeat (20) @(posedge clk);
        zp_run = 0;

        read_zp(8'h28, st);
        if (st[2:0] !== 3'd3)
            $error("zpow2 did not reach STATE_DONE after FORCE_TRIGGER, state=%0d", st[2:0]);
        wcnt = 0;
        for (i = 0; i < 40; i = i + 1) begin
            @(negedge clk);
            zp_s_ready = 1;
            if (zp_s_valid && wcnt < 64) begin words[wcnt] = zp_s_data; wcnt = wcnt + 1; end
            @(posedge clk);
        end
        @(negedge clk); zp_s_ready = 0;
        if (wcnt < 8) $error("zpow2 expected >=8 packed words, got %0d", wcnt);
        for (i = 1; i < wcnt; i = i + 1) begin
            if (words[i][15:8] !== ((words[i][7:0] + 8'd1) & 8'hFF) && words[i][7:0] != 8'd0)
                $error("zpow2 lane discontinuity at %0d: 0x%04x", i, words[i][15:0]);
            if (words[i][7:0] !== ((words[i - 1][15:8] + 8'd1) & 8'hFF) && words[i - 1][15:8] != 8'd0)
                $error("zpow2 word discontinuity at %0d: prev=0x%04x cur=0x%04x", i, words[i-1][15:0], words[i][15:0]);
        end

        $display("LEAN FEATURE GATES AND PER-SIGNAL TRIGGER PASSED");
        $finish;
    end
endmodule
"#
    );

    let out = temp_dir("dbg_lean_trig");
    let comps = collect_sim_components(&[
        (
            FlexibleBufferMode::None,
            DebugRleMode::Off,
            SimTransport::Direct,
        ),
        (
            FlexibleBufferMode::PowerOfTwo,
            DebugRleMode::Off,
            SimTransport::Direct,
        ),
    ]);
    let staged = stage_debugger_project(
        &out,
        "source/dbg_lean_trig_top.luc",
        &[
            ("source/dbg_lean_trig_top.luc", top_luc),
            ("source/core_lean_part.luc", &lean_luc),
            ("source/core_comp_part.luc", &comp_luc),
            ("source/core_zero_raw.luc", &zraw_luc),
            ("source/core_zero_pow2.luc", &zpow2_luc),
        ],
        &comps,
    );
    let tb_path = out.join("dbg_lean_trig_tb.sv");
    fs::write(&tb_path, tb_sv).unwrap();

    run_debugger_bench(
        &out,
        &staged,
        &tb_path,
        "dbg_lean_trig_tb",
        "LEAN FEATURE GATES AND PER-SIGNAL TRIGGER PASSED",
    );
    let _ = fs::remove_dir_all(out);
}
