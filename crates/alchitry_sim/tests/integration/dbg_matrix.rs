use std::fs;

use alchitry_boards::Board;
use alchitry_project::{DebugRleMode, DebuggerGeometry, FlexibleBufferMode};

use super::dbg_common::{
    JTAG_TASKS_SV, SimTransport, collect_sim_components, encode_basic_trigger_bytes,
    encode_compactor_cfg_bytes, generate_composable_core_luc, stage_debugger_project,
};
use super::{run_debugger_bench, temp_dir};

fn fmt_jtag_cfg_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("jtag_shift_byte(8'h{b:02X}, rx);"))
        .collect::<Vec<_>>()
        .join("\n        ")
}

fn fmt_direct_cfg_bytes(task_name: &str, bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{task_name}(8'h{b:02X});"))
        .collect::<Vec<_>>()
        .join("\n        ")
}

/// Tests all 3 `FlexibleBufferMode::None` combinations end-to-end:
///   1. `(None, Off)` via `dbg_jtag_tap_bridge` + `dbg_proto_slave` (Discovery v2, circular wrap, decimation, streaming + overflow)
///   2. `(None, Word)` (`dbg_word_rle` + `dbg_rle_coalescer`, RLE_LONG + inline `32'h8000_0000` trigger marker)
///   3. `(None, Byte)` (`dbg_delta_rle` + `dbg_byte_packer`, `0xE0` keyframe + Long RLE + inline `0xE1` trigger + `0xC*` Sparse-Byte Delta)
#[test]
fn matrix_fixed_buffer_off_word_and_byte_rle_simulation() {
    let g_off = DebuggerGeometry::resolve(
        Board::Au,
        16,
        None,
        32,
        16,
        FlexibleBufferMode::None,
        DebugRleMode::Off,
    )
    .unwrap();
    let g_word = DebuggerGeometry::resolve(
        Board::Au,
        16,
        None,
        32,
        16,
        FlexibleBufferMode::None,
        DebugRleMode::Word,
    )
    .unwrap();
    let g_byte = DebuggerGeometry::resolve(
        Board::Au,
        16,
        None,
        32,
        16,
        FlexibleBufferMode::None,
        DebugRleMode::Byte,
    )
    .unwrap();

    let core_off_luc =
        generate_composable_core_luc("core_none_off", &g_off, 0xCAFE_BABE, 0x1234_5678);
    let core_word_luc =
        generate_composable_core_luc("core_none_word", &g_word, 0x1111_2222, 0x3333_4444);
    let core_byte_luc =
        generate_composable_core_luc("core_none_byte", &g_byte, 0x5555_6666, 0x7777_8888);

    let top_luc = r#"
module dbg_matrix_fixed_top (
    input clk,
    input rst,
    input data_off[16],
    input data_word[16],
    input data_byte[16],

    // JTAG TAP bridge connected to (None, Off)
    input tck,
    input tdi,
    output tdo,
    input sel,
    input capture,
    input shift,
    input update,
    input jtag_reset,

    // Direct bus to (None, Word)
    input rw_valid,
    input rw_write,
    input rw_addr[8],
    input rw_wdata[32],
    output rw_resp_valid,
    output rw_resp_rdata[32],
    input cw_en,
    input cw_data[8],
    output sw_valid,
    output sw_data[32],
    input sw_ready,

    // Direct bus to (None, Byte)
    input rb_valid,
    input rb_write,
    input rb_addr[8],
    input rb_wdata[32],
    output rb_resp_valid,
    output rb_resp_rdata[32],
    input cb_en,
    input cb_data[8],
    output sb_valid,
    output sb_data[32],
    input sb_ready
) {
    core_none_off c_off (.clk(clk), .rst(rst))
    dbg_jtag_tap_bridge bridge (#STREAM_FIFO_DEPTH(32), .clk(clk), .rst(rst))

    core_none_word c_word (.clk(clk), .rst(rst))
    core_none_byte c_byte (.clk(clk), .rst(rst))

    always {
        c_off.data = data_off
        bridge.tck = tck
        bridge.tdi = tdi
        tdo = bridge.tdo
        bridge.sel = sel
        bridge.capture = capture
        bridge.shift = shift
        bridge.update = update
        bridge.jtag_reset = jtag_reset
        c_off.reg_req = bridge.reg_req
        bridge.reg_resp = c_off.reg_resp
        c_off.cfg_shift = bridge.cfg_shift
        bridge.stream_out = c_off.stream_out
        c_off.stream_ready = bridge.stream_ready

        c_word.data = data_word
        c_word.reg_req.valid = rw_valid
        c_word.reg_req.write = rw_write
        c_word.reg_req.addr = rw_addr
        c_word.reg_req.wdata = rw_wdata
        rw_resp_valid = c_word.reg_resp.valid
        rw_resp_rdata = c_word.reg_resp.rdata
        c_word.cfg_shift.en = cw_en
        c_word.cfg_shift.data = cw_data
        sw_valid = c_word.stream_out.valid
        sw_data = c_word.stream_out.data
        c_word.stream_ready = sw_ready

        c_byte.data = data_byte
        c_byte.reg_req.valid = rb_valid
        c_byte.reg_req.write = rb_write
        c_byte.reg_req.addr = rb_addr
        c_byte.reg_req.wdata = rb_wdata
        rb_resp_valid = c_byte.reg_resp.valid
        rb_resp_rdata = c_byte.reg_resp.rdata
        c_byte.cfg_shift.en = cb_en
        c_byte.cfg_shift.data = cb_data
        sb_valid = c_byte.stream_out.valid
        sb_data = c_byte.stream_out.data
        c_byte.stream_ready = sb_ready
    }
}
"#;

    // Trigger configs:
    //   off_trig_rise7: bit 7 rising (3)
    //   off_trig_hi15 : bit 15 high (2) -> impossible for small counter (force-trigger test)
    //   rise_bit0     : bit 0 rising (3)
    let mut rules_rise7 = vec![0u8; 16];
    rules_rise7[7] = 3;
    let cfg_rise7 = fmt_jtag_cfg_bytes(&encode_basic_trigger_bytes(&rules_rise7));

    let mut rules_hi15 = vec![0u8; 16];
    rules_hi15[15] = 2;
    let cfg_hi15 = fmt_jtag_cfg_bytes(&encode_basic_trigger_bytes(&rules_hi15));

    let mut rules_rise0 = vec![0u8; 16];
    rules_rise0[0] = 3;
    let cfg_word_rise0 =
        fmt_direct_cfg_bytes("shift_cw", &encode_basic_trigger_bytes(&rules_rise0));
    let cfg_byte_rise0 =
        fmt_direct_cfg_bytes("shift_cb", &encode_basic_trigger_bytes(&rules_rise0));

    let tb_sv = format!(
        r#"`timescale 1ns/1ps

module dbg_matrix_fixed_tb;
    logic clk = 1'b0;
    logic rst = 1'b1;
    logic [15:0] data_off = 16'd0;
    logic [15:0] data_word = 16'hCAFE;
    logic [15:0] data_byte = 16'h1122;

    logic tck = 1'b0, tdi = 1'b0, tdo;
    logic sel = 1'b0, capture = 1'b0, shift = 1'b0, update = 1'b0, jtag_reset = 1'b0;

    logic rw_valid = 0, rw_write = 0, cw_en = 0, sw_ready = 0;
    logic [7:0] rw_addr = 0, cw_data = 0;
    logic [31:0] rw_wdata = 0, rw_resp_rdata, sw_data;
    logic rw_resp_valid, sw_valid;

    logic rb_valid = 0, rb_write = 0, cb_en = 0, sb_ready = 0;
    logic [7:0] rb_addr = 0, cb_data = 0;
    logic [31:0] rb_wdata = 0, rb_resp_rdata, sb_data;
    logic rb_resp_valid, sb_valid;

    always #5 clk = ~clk;

    dbg_matrix_fixed_top dut (.*);

    logic counter_en = 1'b0;
    always @(posedge clk) begin
        if (rst) data_off <= 16'd0;
        else if (counter_en) data_off <= data_off + 16'd1;
    end

    {JTAG_TASKS_SV}

    logic [31:0] captured_words [0:63];
    integer captured_count;

    task automatic jtag_read_burst_frames(input integer num_frames);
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
                if (frame_buf[0] !== 8'h5A) $error("Frame %0d missing 0x5A sync", f);
                if (frame_buf[63][3:0] !== f[3:0]) $error("Frame %0d seq mismatch", f);
                vmask = {{frame_buf[62][6:0], frame_buf[61]}};
                for (s = 0; s < 15; s = s + 1) begin
                    if (vmask[s]) begin
                        captured_words[captured_count] = {{
                            frame_buf[1 + s*4 + 3], frame_buf[1 + s*4 + 2],
                            frame_buf[1 + s*4 + 1], frame_buf[1 + s*4 + 0]
                        }};
                        captured_count = captured_count + 1;
                    end
                end
            end
            jtag_end_dr();
        end
    endtask

    task automatic write_w(input logic [7:0] addr, input logic [31:0] val);
        begin
            @(negedge clk); rw_valid = 1; rw_write = 1; rw_addr = addr; rw_wdata = val;
            @(negedge clk); rw_valid = 0; rw_write = 0;
        end
    endtask

    task automatic read_w(input logic [7:0] addr, output logic [31:0] val);
        begin
            @(negedge clk); rw_valid = 1; rw_write = 0; rw_addr = addr;
            @(negedge clk); rw_valid = 0;
            val = rw_resp_rdata;
        end
    endtask

    task automatic shift_cw(input logic [7:0] b);
        begin
            @(negedge clk); cw_en = 1; cw_data = b;
            @(negedge clk); cw_en = 0;
        end
    endtask

    task automatic write_b(input logic [7:0] addr, input logic [31:0] val);
        begin
            @(negedge clk); rb_valid = 1; rb_write = 1; rb_addr = addr; rb_wdata = val;
            @(negedge clk); rb_valid = 0; rb_write = 0;
        end
    endtask

    task automatic read_b(input logic [7:0] addr, output logic [31:0] val);
        begin
            @(negedge clk); rb_valid = 1; rb_write = 0; rb_addr = addr;
            @(negedge clk); rb_valid = 0;
            val = rb_resp_rdata;
        end
    endtask

    task automatic shift_cb(input logic [7:0] b);
        begin
            @(negedge clk); cb_en = 1; cb_data = b;
            @(negedge clk); cb_en = 0;
        end
    endtask

    logic [31:0] words_w [0:63];
    integer cnt_w = 0;
    logic [31:0] words_b [0:63];
    integer cnt_b = 0;
    logic [7:0] byte_stream [0:255];

    always @(posedge clk) begin
        if (!rst && sw_valid && sw_ready) begin
            words_w[cnt_w] <= sw_data;
            cnt_w <= cnt_w + 1;
        end
        if (!rst && sb_valid && sb_ready) begin
            words_b[cnt_b] <= sb_data;
            cnt_b <= cnt_b + 1;
        end
    end

    logic [7:0] st_byte, rx;
    logic [31:0] reg_val, status_reg, sample_cnt, trig_pos, dropped;
    logic [15:0] expected_val;
    integer i, poll, total_w, found_trig_marker, found_e1_delta, idx;

    initial begin
        repeat (5) @(negedge clk);
        rst = 1'b0;
        repeat (5) @(negedge clk);

        // =================================================================
        // 1. (None, Off) via JTAG TAP bridge: Discovery v2 + Circular Wrap + Decim + Stream
        // =================================================================
        jtag_status(st_byte);
        if (st_byte[3:0] !== 4'hA) $error("Expected alive nibble 0xA, got 0x%02x", st_byte);
        jtag_read_reg(8'h00, reg_val);
        if (reg_val !== 32'h41444202) $error("MAGIC_VER mismatch: 0x%08x", reg_val);
        jtag_read_reg(8'h04, reg_val);
        if (reg_val !== 32'hCAFEBABE) $error("SCHEMA_LO mismatch: 0x%08x", reg_val);
        jtag_read_reg(8'h08, reg_val);
        if (reg_val !== 32'h12345678) $error("SCHEMA_HI mismatch: 0x%08x", reg_val);
        jtag_read_reg(8'h0C, reg_val);
        if (reg_val !== {{2'b00, 10'd16, 10'd16, 10'd16}}) $error("GEOMETRY mismatch: 0x%08x", reg_val);
        jtag_read_reg(8'h10, reg_val);
        if (reg_val !== {{8'd{off_rw}, 16'd32, 8'd0}}) $error("RAM_INFO mismatch: 0x%08x", reg_val);
        jtag_read_reg(8'h14, reg_val);
        if (reg_val !== 32'h{off_caps:08X}) $error("CAPS mismatch: 0x%08x", reg_val);

        // Circular pre/post trigger on bit 7 rising (byte-wide cfg shift)
        jtag_begin_dr();
        jtag_shift_byte(8'hC0, rx);
        {cfg_rise7}
        jtag_end_dr();
        repeat (16) @(posedge clk);

        jtag_write_reg(8'h20, 32'h0000000A); // post_trigger_words = 10
        jtag_write_reg(8'h24, 32'h00000000); // decim = 0
        jtag_write_reg(8'h18, 32'h00000001); // ARM
        repeat (20) @(posedge clk);

        counter_en = 1'b1;
        status_reg = 32'd0;
        for (poll = 0; poll < 40; poll = poll + 1) begin
            repeat (10) @(posedge clk);
            jtag_read_reg(8'h28, status_reg);
            if (status_reg[2:0] == 3'd3) poll = 40;
        end
        counter_en = 1'b0;
        if (status_reg[2:0] !== 3'd3 || status_reg[3] !== 1'b1)
            $error("(None,Off) did not reach DONE+wrapped (status=0x%08x)", status_reg);

        jtag_read_reg(8'h30, sample_cnt);
        jtag_read_reg(8'h38, trig_pos);
        if ((sample_cnt - trig_pos) !== 32'd11)
            $error("Expected 10 post-trigger samples (cnt=%0d trig=%0d)", sample_cnt, trig_pos);

        captured_count = 0;
        jtag_read_burst_frames(3);
        if (captured_count !== 32) $error("Expected 32 words, got %0d", captured_count);
        for (i = 0; i < 32; i = i + 1) begin
            expected_val = 16'd107 + i[15:0];
            if (captured_words[i][15:0] !== expected_val)
                $error("Circular sample[%0d] mismatch: got %0d, expected %0d", i, captured_words[i][15:0], expected_val);
        end

        // Decimation (every 16th clock) + Force Trigger
        jtag_write_reg(8'h18, 32'h00000004);
        jtag_flush_stream();
        jtag_begin_dr();
        jtag_shift_byte(8'hC0, rx);
        {cfg_hi15}
        jtag_end_dr();
        repeat (16) @(posedge clk);
        jtag_write_reg(8'h20, 32'h00000004);
        jtag_write_reg(8'h24, 32'h0000000F); // decim_div = 15
        counter_en = 1'b1;
        jtag_write_reg(8'h18, 32'h00000001); // ARM
        repeat (32) @(posedge clk);
        jtag_write_reg(8'h18, 32'h00000002); // FORCE
        repeat (100) @(posedge clk);
        counter_en = 1'b0;
        jtag_read_reg(8'h28, status_reg);
        if (status_reg[2:0] !== 3'd3 || status_reg[3] !== 1'b0)
            $error("Force trigger expected DONE without wrap (status=0x%08x)", status_reg);
        jtag_read_reg(8'h30, sample_cnt);
        captured_count = 0;
        jtag_read_burst_frames(2);
        if (captured_count !== sample_cnt) $error("Partial capture count mismatch");
        for (i = 1; i < captured_count; i = i + 1) begin
            if (captured_words[i][15:0] !== (captured_words[i-1][15:0] + 16'd16))
                $error("Decimation stride mismatch at [%0d]", i);
        end

        // Streaming mode + overflow detection
        jtag_write_reg(8'h18, 32'h00000004);
        jtag_flush_stream();
        jtag_write_reg(8'h24, 32'h0000000F);
        counter_en = 1'b1;
        jtag_write_reg(8'h18, 32'h00000009); // ARM | STREAM_MODE
        repeat (200) @(posedge clk);
        captured_count = 0;
        jtag_read_burst_frames(2);
        if (captured_count < 8) $error("Expected live streamed words, got %0d", captured_count);
        for (i = 1; i < captured_count; i = i + 1) begin
            if (captured_words[i][15:0] !== (captured_words[i-1][15:0] + 16'd16))
                $error("Streaming stride mismatch at [%0d]", i);
        end
        jtag_write_reg(8'h24, 32'h00000000);
        repeat (100) @(posedge clk);
        counter_en = 1'b0;
        jtag_read_reg(8'h28, status_reg);
        jtag_read_reg(8'h3C, dropped);
        if (status_reg[4] !== 1'b1 || dropped == 32'd0)
            $error("Expected overflow_seen=1 and dropped>0 (st=0x%08x drop=%0d)", status_reg, dropped);
        jtag_write_reg(8'h18, 32'h00000004);
        jtag_flush_stream();

        // =================================================================
        // 2. (None, Word): Word-RLE compression + inline 32'h8000_0000 trigger marker
        // =================================================================
        read_w(8'h00, reg_val);
        if (reg_val !== 32'h41444202) $error("(None,Word) MAGIC mismatch");
        read_w(8'h14, reg_val);
        if (reg_val !== 32'h{word_caps:08X}) $error("(None,Word) CAPS mismatch: 0x%08x", reg_val);

        {cfg_word_rise0}
        data_word = 16'hCAFE; // bit 0 == 0
        write_w(8'h20, 32'd4); // 4 post-trigger entries
        write_w(8'h18, 32'h00000011); // ARM | RLE_ENABLE
        repeat (400) @(negedge clk);
        data_word = 16'hBEEF; // bit 0 rises 0->1 -> TRIGGER!
        @(negedge clk); data_word = 16'hBEE0;
        @(negedge clk); data_word = 16'hBEE2;
        @(negedge clk); data_word = 16'hBEE4;
        @(negedge clk); data_word = 16'hBEE6;
        repeat (10) @(negedge clk);

        read_w(8'h28, status_reg);
        if (status_reg[2:0] !== 3'd3) $error("(None,Word) did not reach DONE (st=0x%08x)", status_reg);

        sw_ready = 1'b1;
        repeat (30) @(negedge clk);
        sw_ready = 1'b0;

        if (cnt_w < 5 || cnt_w > 14) $error("(None,Word) unexpected stream count %0d", cnt_w);
        total_w = 0;
        found_trig_marker = 0;
        for (i = 0; i < cnt_w; i = i + 1) begin
            if (words_w[i] == 32'h80000000) begin
                if (i + 1 < cnt_w && words_w[i+1][15:0] == 16'hBEEF) begin
                    found_trig_marker = 1;
                end else begin
                    $error("(None,Word) TRIG_MARKER not followed by 0xBEEF (got 0x%08x)", words_w[i+1]);
                end
            end else if (words_w[i][31]) begin
                total_w = total_w + words_w[i][30:0];
            end else begin
                total_w = total_w + 1 + words_w[i][30:24];
            end
        end
        if (!found_trig_marker) $error("(None,Word) missing inline 0x80000000 trigger marker before 0xBEEF");
        if (total_w < 400) $error("(None,Word) reconstructed only %0d cycles (expected >= 400)", total_w);

        // =================================================================
        // 3. (None, Byte): Paged Byte-Stream RLE + Sparse-Byte Delta + 0xE1 Trigger
        // =================================================================
        read_b(8'h00, reg_val);
        if (reg_val !== 32'h41444202) $error("(None,Byte) MAGIC mismatch");
        read_b(8'h10, reg_val);
        if (reg_val !== {{8'd{byte_rw}, 16'd32, 8'd{byte_pw}}}) $error("(None,Byte) RAM_INFO mismatch: 0x%08x", reg_val);
        read_b(8'h14, reg_val);
        if (reg_val !== 32'h{byte_caps:08X}) $error("(None,Byte) CAPS mismatch: 0x%08x", reg_val);

        {cfg_byte_rise0}
        data_byte = 16'h1122; // bit 0 == 0
        write_b(8'h20, 32'd6); // 6 post-trigger BRAM words
        write_b(8'h18, 32'h00000011); // ARM | RLE_ENABLE
        repeat (200) @(negedge clk);
        // Trigger on rising bit 0 while keeping upper byte 0x11 constant -> Sparse-Byte Delta (0xC1, 0x23)!
        for (i = 0; i < 30; i = i + 1) begin
            @(negedge clk);
            data_byte = 16'h1123 + i[15:0];
        end
        repeat (10) @(negedge clk);

        read_b(8'h28, status_reg);
        if (status_reg[2:0] !== 3'd3) $error("(None,Byte) did not reach DONE (st=0x%08x)", status_reg);

        sb_ready = 1'b1;
        repeat (40) @(negedge clk);
        sb_ready = 1'b0;

        if (cnt_b < 7) $error("(None,Byte) expected >= 7 words, got %0d", cnt_b);
        for (i = 0; i < cnt_b; i = i + 1) begin
            byte_stream[i*4 + 0] = words_b[i][7:0];
            byte_stream[i*4 + 1] = words_b[i][15:8];
            byte_stream[i*4 + 2] = words_b[i][23:16];
            byte_stream[i*4 + 3] = words_b[i][31:24];
        end
        // Byte 0..2 MUST be Keyframe 0xE0 + 0x22 + 0x11
        if (byte_stream[0] !== 8'hE0 || byte_stream[1] !== 8'h22 || byte_stream[2] !== 8'h11)
            $error("(None,Byte) Page 0 keyframe mismatch: %02x %02x %02x", byte_stream[0], byte_stream[1], byte_stream[2]);
        // Byte 3 MUST be Long RLE header (10xx_xxxx) for 200-cycle run
        if (byte_stream[3][7:6] !== 2'b10)
            $error("(None,Byte) Expected Long RLE after keyframe, got 0x%02x", byte_stream[3]);
        // Immediately after 4-byte Long RLE (bytes 3..6), bytes 7..9 MUST be 0xE1 + 0xC1 (delta mask=0001) + 0x23!
        found_e1_delta = (byte_stream[7] == 8'hE1 && byte_stream[8] == 8'hC1 && byte_stream[9] == 8'h23);
        if (!found_e1_delta)
            $error("(None,Byte) Expected 0xE1 + 0xC1 + 0x23 at bytes[7..9], got %02x %02x %02x",
                byte_stream[7], byte_stream[8], byte_stream[9]);

        $display("MATRIX FIXED BUFFER TESTS PASSED (word_rle=%0d cyc, byte_words=%0d)", total_w, cnt_b);
        $finish;
    end
endmodule
"#,
        off_rw = g_off.ram_width,
        off_caps = g_off.capabilities,
        word_caps = g_word.capabilities,
        byte_rw = g_byte.ram_width,
        byte_pw = g_byte.page_words,
        byte_caps = g_byte.capabilities,
    );

    let out = temp_dir("dbg_matrix_fixed");
    let comps = collect_sim_components(&[
        (
            FlexibleBufferMode::None,
            DebugRleMode::Off,
            SimTransport::Jtag,
        ),
        (
            FlexibleBufferMode::None,
            DebugRleMode::Word,
            SimTransport::Direct,
        ),
        (
            FlexibleBufferMode::None,
            DebugRleMode::Byte,
            SimTransport::Direct,
        ),
    ]);
    let staged = stage_debugger_project(
        &out,
        "source/dbg_matrix_fixed_top.luc",
        &[
            ("source/dbg_matrix_fixed_top.luc", top_luc),
            ("source/core_none_off.luc", &core_off_luc),
            ("source/core_none_word.luc", &core_word_luc),
            ("source/core_none_byte.luc", &core_byte_luc),
        ],
        &comps,
    );
    let tb_path = out.join("dbg_matrix_fixed_tb.sv");
    fs::write(&tb_path, tb_sv).unwrap();

    run_debugger_bench(
        &out,
        &staged,
        &tb_path,
        "dbg_matrix_fixed_tb",
        "MATRIX FIXED BUFFER TESTS PASSED",
    );
    let _ = fs::remove_dir_all(out);
}

/// Tests all 3 `FlexibleBufferMode::PowerOfTwo` combinations end-to-end:
///   1. `(PowerOfTwo, Off)`: 2-bit compaction (bits 3 & 12) -> 8x RAM reuse
///   2. `(PowerOfTwo, Word)`: 1-bit compaction (bit 9) + Word-RLE + inline trigger marker
///   3. `(PowerOfTwo, Byte)`: 2-bit compaction -> `dbg_packer_pow2` -> `dbg_delta_rle` (`k_active=16`) -> `dbg_byte_packer`
#[test]
fn matrix_pow2_buffer_off_word_and_byte_rle_simulation() {
    let g_off = DebuggerGeometry::resolve(
        Board::Au,
        16,
        None,
        32,
        16,
        FlexibleBufferMode::PowerOfTwo,
        DebugRleMode::Off,
    )
    .unwrap();
    let g_word = DebuggerGeometry::resolve(
        Board::Au,
        16,
        None,
        32,
        16,
        FlexibleBufferMode::PowerOfTwo,
        DebugRleMode::Word,
    )
    .unwrap();
    let g_byte = DebuggerGeometry::resolve(
        Board::Au,
        16,
        None,
        32,
        16,
        FlexibleBufferMode::PowerOfTwo,
        DebugRleMode::Byte,
    )
    .unwrap();

    let core_off_luc =
        generate_composable_core_luc("core_pow2_off", &g_off, 0xAAAA_0001, 0x0000_0001);
    let core_word_luc =
        generate_composable_core_luc("core_pow2_word", &g_word, 0xAAAA_0002, 0x0000_0002);
    let core_byte_luc =
        generate_composable_core_luc("core_pow2_byte", &g_byte, 0xAAAA_0003, 0x0000_0003);

    let top_luc = r#"
module dbg_matrix_pow2_top (
    input clk,
    input rst,
    input data_off[16],
    input data_word[16],
    input data_byte[16],

    input ro_valid, input ro_write, input ro_addr[8], input ro_wdata[32],
    output ro_resp_valid, output ro_resp_rdata[32],
    input co_en, input co_data[8],
    output so_valid, output so_data[32], input so_ready,

    input rw_valid, input rw_write, input rw_addr[8], input rw_wdata[32],
    output rw_resp_valid, output rw_resp_rdata[32],
    input cw_en, input cw_data[8],
    output sw_valid, output sw_data[32], input sw_ready,

    input rb_valid, input rb_write, input rb_addr[8], input rb_wdata[32],
    output rb_resp_valid, output rb_resp_rdata[32],
    input cb_en, input cb_data[8],
    output sb_valid, output sb_data[32], input sb_ready
) {
    core_pow2_off  c_off  (.clk(clk), .rst(rst))
    core_pow2_word c_word (.clk(clk), .rst(rst))
    core_pow2_byte c_byte (.clk(clk), .rst(rst))

    always {
        c_off.data = data_off
        c_off.reg_req.valid = ro_valid; c_off.reg_req.write = ro_write
        c_off.reg_req.addr = ro_addr;   c_off.reg_req.wdata = ro_wdata
        ro_resp_valid = c_off.reg_resp.valid; ro_resp_rdata = c_off.reg_resp.rdata
        c_off.cfg_shift.en = co_en; c_off.cfg_shift.data = co_data
        so_valid = c_off.stream_out.valid; so_data = c_off.stream_out.data
        c_off.stream_ready = so_ready

        c_word.data = data_word
        c_word.reg_req.valid = rw_valid; c_word.reg_req.write = rw_write
        c_word.reg_req.addr = rw_addr;   c_word.reg_req.wdata = rw_wdata
        rw_resp_valid = c_word.reg_resp.valid; rw_resp_rdata = c_word.reg_resp.rdata
        c_word.cfg_shift.en = cw_en; c_word.cfg_shift.data = cw_data
        sw_valid = c_word.stream_out.valid; sw_data = c_word.stream_out.data
        c_word.stream_ready = sw_ready

        c_byte.data = data_byte
        c_byte.reg_req.valid = rb_valid; c_byte.reg_req.write = rb_write
        c_byte.reg_req.addr = rb_addr;   c_byte.reg_req.wdata = rb_wdata
        rb_resp_valid = c_byte.reg_resp.valid; rb_resp_rdata = c_byte.reg_resp.rdata
        c_byte.cfg_shift.en = cb_en; c_byte.cfg_shift.data = cb_data
        sb_valid = c_byte.stream_out.valid; sb_data = c_byte.stream_out.data
        c_byte.stream_ready = sb_ready
    }
}
"#;

    let mut mask_2bit = vec![false; 16];
    mask_2bit[3] = true;
    mask_2bit[12] = true;
    let rules_x = vec![0u8; 16];
    let cfg_2bit = encode_compactor_cfg_bytes(&rules_x, &mask_2bit);

    let mut mask_1bit = vec![false; 16];
    mask_1bit[9] = true;
    let mut rules_fall9 = vec![0u8; 16];
    rules_fall9[9] = 4; // TRIG_FALL
    let cfg_1bit = encode_compactor_cfg_bytes(&rules_fall9, &mask_1bit);

    let mut rules_fall3 = vec![0u8; 16];
    rules_fall3[3] = 4; // TRIG_FALL on bit 3
    let cfg_2bit_fall3 = encode_compactor_cfg_bytes(&rules_fall3, &mask_2bit);

    let send_off = fmt_direct_cfg_bytes("shift_co", &cfg_2bit);
    let send_word = fmt_direct_cfg_bytes("shift_cw", &cfg_1bit);
    let send_byte = fmt_direct_cfg_bytes("shift_cb", &cfg_2bit_fall3);

    let tb_sv = format!(
        r#"`timescale 1ns/1ps

module dbg_matrix_pow2_tb;
    logic clk = 1'b0, rst = 1'b1;
    logic [15:0] data_off = 0, data_word = 16'h0200, data_byte = 16'h1008;

    logic ro_valid = 0, ro_write = 0, co_en = 0, so_ready = 0;
    logic [7:0] ro_addr = 0, co_data = 0;
    logic [31:0] ro_wdata = 0, ro_resp_rdata, so_data;
    logic ro_resp_valid, so_valid;

    logic rw_valid = 0, rw_write = 0, cw_en = 0, sw_ready = 0;
    logic [7:0] rw_addr = 0, cw_data = 0;
    logic [31:0] rw_wdata = 0, rw_resp_rdata, sw_data;
    logic rw_resp_valid, sw_valid;

    logic rb_valid = 0, rb_write = 0, cb_en = 0, sb_ready = 0;
    logic [7:0] rb_addr = 0, cb_data = 0;
    logic [31:0] rb_wdata = 0, rb_resp_rdata, sb_data;
    logic rb_resp_valid, sb_valid;

    always #5 clk = ~clk;

    dbg_matrix_pow2_top dut (.*);

    task automatic write_o(input logic [7:0] addr, input logic [31:0] val);
        begin @(negedge clk); ro_valid = 1; ro_write = 1; ro_addr = addr; ro_wdata = val; @(negedge clk); ro_valid = 0; ro_write = 0; end
    endtask
    task automatic read_o(input logic [7:0] addr, output logic [31:0] val);
        begin @(negedge clk); ro_valid = 1; ro_write = 0; ro_addr = addr; @(negedge clk); ro_valid = 0; val = ro_resp_rdata; end
    endtask
    task automatic shift_co(input logic [7:0] b);
        begin @(negedge clk); co_en = 1; co_data = b; @(negedge clk); co_en = 0; end
    endtask

    task automatic write_w(input logic [7:0] addr, input logic [31:0] val);
        begin @(negedge clk); rw_valid = 1; rw_write = 1; rw_addr = addr; rw_wdata = val; @(negedge clk); rw_valid = 0; rw_write = 0; end
    endtask
    task automatic read_w(input logic [7:0] addr, output logic [31:0] val);
        begin @(negedge clk); rw_valid = 1; rw_write = 0; rw_addr = addr; @(negedge clk); rw_valid = 0; val = rw_resp_rdata; end
    endtask
    task automatic shift_cw(input logic [7:0] b);
        begin @(negedge clk); cw_en = 1; cw_data = b; @(negedge clk); cw_en = 0; end
    endtask

    task automatic write_b(input logic [7:0] addr, input logic [31:0] val);
        begin @(negedge clk); rb_valid = 1; rb_write = 1; rb_addr = addr; rb_wdata = val; @(negedge clk); rb_valid = 0; rb_write = 0; end
    endtask
    task automatic read_b(input logic [7:0] addr, output logic [31:0] val);
        begin @(negedge clk); rb_valid = 1; rb_write = 0; rb_addr = addr; @(negedge clk); rb_valid = 0; val = rb_resp_rdata; end
    endtask
    task automatic shift_cb(input logic [7:0] b);
        begin @(negedge clk); cb_en = 1; cb_data = b; @(negedge clk); cb_en = 0; end
    endtask

    logic [31:0] words_o [0:63]; integer cnt_o = 0;
    logic [31:0] words_w [0:63]; integer cnt_w = 0;
    logic [31:0] words_b [0:63]; integer cnt_b = 0;
    logic [7:0] bbytes [0:255];

    always @(posedge clk) begin
        if (!rst && so_valid && so_ready) begin words_o[cnt_o] <= so_data; cnt_o <= cnt_o + 1; end
        if (!rst && sw_valid && sw_ready) begin words_w[cnt_w] <= sw_data; cnt_w <= cnt_w + 1; end
        if (!rst && sb_valid && sb_ready) begin words_b[cnt_b] <= sb_data; cnt_b <= cnt_b + 1; end
    end

    logic pat_off_en = 1'b0;
    logic [15:0] cyc_off = 16'd0;
    always @(posedge clk) begin
        if (rst) begin
            cyc_off <= 16'd0;
            data_off <= 16'd0;
        end else if (pat_off_en) begin
            cyc_off <= cyc_off + 16'd1;
            data_off <= {{3'b0, cyc_off[1], 8'b0, cyc_off[0], 3'b0}};
        end
    end

    logic [31:0] reg_val;
    integer i, total_rle, found_trig, found_e1;

    initial begin
        repeat (5) @(negedge clk);
        rst = 1'b0;
        repeat (5) @(negedge clk);

        // =================================================================
        // 1. (PowerOfTwo, Off): 2 active bits (3 & 12) -> 8x RAM reuse
        // =================================================================
        read_o(8'h14, reg_val);
        if (reg_val !== 32'h{off_caps:08X}) $error("(Pow2,Off) CAPS mismatch: 0x%08x", reg_val);

        {send_off}
        write_o(8'h1C, 32'h00001002); // k_active=2, log2_k=1
        write_o(8'h20, 32'd31);       // 32 words = 256 samples
        pat_off_en = 1'b1;
        repeat (4) @(negedge clk);
        write_o(8'h18, 32'h00000001); // ARM
        repeat (300) @(negedge clk);
        pat_off_en = 1'b0;
        read_o(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd3) $error("(Pow2,Off) did not reach DONE (st=0x%08x)", reg_val);

        so_ready = 1'b1; repeat (40) @(negedge clk); so_ready = 1'b0;
        if (cnt_o !== 32) $error("(Pow2,Off) expected 32 words, got %0d", cnt_o);
        for (i = 0; i < 32; i = i + 1) begin
            if (words_o[i][15:0] !== 16'hE4E4 && words_o[i][15:0] !== 16'h3939 &&
                words_o[i][15:0] !== 16'h4E4E && words_o[i][15:0] !== 16'h9393)
                $error("(Pow2,Off) word[%0d] mismatch: 0x%04x", i, words_o[i][15:0]);
        end

        // =================================================================
        // 2. (PowerOfTwo, Word): 1-bit compaction + Word RLE + inline trigger
        // =================================================================
        read_w(8'h14, reg_val);
        if (reg_val !== 32'h{word_caps:08X}) $error("(Pow2,Word) CAPS mismatch: 0x%08x", reg_val);

        {send_word}
        write_w(8'h1C, 32'h00000001); // k_active=1, log2_k=0 (16 samples/word)
        write_w(8'h20, 32'd4);        // 4 post-trigger entries
        data_word = 16'h0200;         // bit 9 high
        write_w(8'h18, 32'h00000011); // ARM | RLE_ENABLE
        repeat (2000) @(negedge clk);
        for (i = 0; i < 200; i = i + 1) begin
            @(negedge clk);
            data_word = (((i[0] ^ i[4] ^ i[5]) == 1'b1) ? 16'h0200 : 16'h0000);
        end
        read_w(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd3) $error("(Pow2,Word) did not reach DONE (st=0x%08x)", reg_val);

        sw_ready = 1'b1; repeat (30) @(negedge clk); sw_ready = 1'b0;
        if (cnt_w < 4 || cnt_w > 16) $error("(Pow2,Word) expected 4..16 words, got %0d", cnt_w);
        total_rle = 0;
        found_trig = 0;
        for (i = 0; i < cnt_w; i = i + 1) begin
            if (words_w[i] == 32'h80000000) found_trig = 1;
            else if (words_w[i][31]) total_rle = total_rle + words_w[i][30:0];
            else total_rle = total_rle + 1 + words_w[i][30:24];
        end
        if (!found_trig) $error("(Pow2,Word) missing inline trigger marker");
        if (total_rle < 100) $error("(Pow2,Word) reconstructed only %0d packed words", total_rle);

        // =================================================================
        // 3. (PowerOfTwo, Byte): 2-bit compaction -> full 16b words into dbg_delta_rle!
        //    Verifies BOTH bytes of the 16b pow2-packed word survive (k_active tied to 16, NOT 2!)
        // =================================================================
        read_b(8'h14, reg_val);
        if (reg_val !== 32'h{byte_caps:08X}) $error("(Pow2,Byte) CAPS mismatch: 0x%08x", reg_val);

        {send_byte}
        write_b(8'h1C, 32'h00001002); // k_active=2, log2_k=1 -> 8 samples/16b word
        write_b(8'h20, 32'd6);        // 6 post-trigger words
        data_byte = 16'h1008;         // bit 12=1, bit 3=1 -> packed 16b word = 16'hFFFF!
        write_b(8'h18, 32'h00000011); // ARM | RLE_ENABLE
        repeat (160) @(negedge clk);  // 20 packed words of 16'hFFFF
        // Drop bit 3 (triggers!) and emit varying 2-bit patterns across both bytes of packed 16b word
        for (i = 0; i < 200; i = i + 1) begin
            @(negedge clk);
            data_byte = {{3'b0, (i[3] ^ i[0]), 8'b0, (i[2] ^ i[1]), 3'b0}};
        end
        read_b(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd3) $error("(Pow2,Byte) did not reach DONE (st=0x%08x)", reg_val);

        sb_ready = 1'b1; repeat (40) @(negedge clk); sb_ready = 1'b0;
        if (cnt_b < 7) $error("(Pow2,Byte) expected >= 7 words, got %0d", cnt_b);
        for (i = 0; i < cnt_b; i = i + 1) begin
            bbytes[i*4 + 0] = words_b[i][7:0];
            bbytes[i*4 + 1] = words_b[i][15:8];
            bbytes[i*4 + 2] = words_b[i][23:16];
            bbytes[i*4 + 3] = words_b[i][31:24];
        end
        // Keyframe MUST be 0xE0, 0xFF, 0xFF (proving upper byte 0xFF was NOT zeroed out!)
        if (bbytes[0] !== 8'hE0 || bbytes[1] !== 8'hFF || bbytes[2] !== 8'hFF)
            $error("(Pow2,Byte) Keyframe lost upper packed byte! got %02x %02x %02x", bbytes[0], bbytes[1], bbytes[2]);
        // Byte 3 must be Short RLE (0xxx_xxxx) for the ~19 repeated 0xFFFF packed words
        if (bbytes[3][7] !== 1'b0)
            $error("(Pow2,Byte) Expected Short RLE after 0xFFFF keyframe, got 0x%02x", bbytes[3]);
        // Byte 4 must be inline trigger 0xE1!
        found_e1 = (bbytes[4] == 8'hE1);
        if (!found_e1)
            $error("(Pow2,Byte) Expected inline 0xE1 trigger at byte 4, got 0x%02x", bbytes[4]);

        $display("MATRIX POW2 BUFFER TESTS PASSED (off=32w, word_rle=%0d, byte=%0dw)", total_rle, cnt_b);
        $finish;
    end
endmodule
"#,
        off_caps = g_off.capabilities,
        word_caps = g_word.capabilities,
        byte_caps = g_byte.capabilities,
    );

    let out = temp_dir("dbg_matrix_pow2");
    let comps = collect_sim_components(&[
        (
            FlexibleBufferMode::PowerOfTwo,
            DebugRleMode::Off,
            SimTransport::Direct,
        ),
        (
            FlexibleBufferMode::PowerOfTwo,
            DebugRleMode::Word,
            SimTransport::Direct,
        ),
        (
            FlexibleBufferMode::PowerOfTwo,
            DebugRleMode::Byte,
            SimTransport::Direct,
        ),
    ]);
    let staged = stage_debugger_project(
        &out,
        "source/dbg_matrix_pow2_top.luc",
        &[
            ("source/dbg_matrix_pow2_top.luc", top_luc),
            ("source/core_pow2_off.luc", &core_off_luc),
            ("source/core_pow2_word.luc", &core_word_luc),
            ("source/core_pow2_byte.luc", &core_byte_luc),
        ],
        &comps,
    );
    let tb_path = out.join("dbg_matrix_pow2_tb.sv");
    fs::write(&tb_path, tb_sv).unwrap();

    run_debugger_bench(
        &out,
        &staged,
        &tb_path,
        "dbg_matrix_pow2_tb",
        "MATRIX POW2 BUFFER TESTS PASSED",
    );
    let _ = fs::remove_dir_all(out);
}

/// Tests all 3 `FlexibleBufferMode::ByteExact` combinations end-to-end:
///   1. `(ByteExact, Off)`: 24-bit sub-byte packing ($k=2$ -> 16 samples/32b word) AND
///      non-divisor 3-byte samples in 4-byte BRAM words across circular wrap!
///   2. `(ByteExact, Word)`: `dbg_sub_byte_packer` + `dbg_delta_rle(#ENABLE_DELTA(0))` + `dbg_byte_packer`
///      (verifies `CAP_RLE_DELTA == 0` and only `0xE0`/`0xD0`/RLE tokens — zero `0xC*` delta tokens!)
///   3. `(ByteExact, Byte)`: 48-bit (`NUM_BYTES=6`, `RAM_BYTES=8`, `PAGE_WORDS=8`) Sparse-Byte Delta
///      (`0xC0 + 1B mask + changed byte`), inline `0xE1` trigger, and multi-page Keyframe rollover!
#[test]
fn matrix_byte_exact_buffer_off_word_and_byte_rle_simulation() {
    let g_off = DebuggerGeometry::resolve(
        Board::Au,
        24,
        Some(24),
        32,
        16,
        FlexibleBufferMode::ByteExact,
        DebugRleMode::Off,
    )
    .unwrap();
    let g_word = DebuggerGeometry::resolve(
        Board::Au,
        24,
        Some(24),
        32,
        16,
        FlexibleBufferMode::ByteExact,
        DebugRleMode::Word,
    )
    .unwrap();
    let mut g_byte = DebuggerGeometry::resolve(
        Board::Au,
        48,
        Some(48),
        32,
        16,
        FlexibleBufferMode::ByteExact,
        DebugRleMode::Byte,
    )
    .unwrap();
    // Use PAGE_WORDS=8 (2 full pages in 16 words) to verify multi-page rollover concisely
    g_byte.page_words = 8;

    let core_off_luc =
        generate_composable_core_luc("core_byte_off", &g_off, 0xBBBB_0001, 0x0000_0001);
    let core_word_luc =
        generate_composable_core_luc("core_byte_word", &g_word, 0xBBBB_0002, 0x0000_0002);
    let core_byte_luc =
        generate_composable_core_luc("core_byte_byte", &g_byte, 0xBBBB_0003, 0x0000_0003);

    let top_luc = r#"
module dbg_matrix_byte_top (
    input clk,
    input rst,
    input data_off[24],
    input data_word[24],
    input data_byte[48],

    input ro_valid, input ro_write, input ro_addr[8], input ro_wdata[32],
    output ro_resp_valid, output ro_resp_rdata[32],
    input co_en, input co_data[8],
    output so_valid, output so_data[32], input so_ready,

    input rw_valid, input rw_write, input rw_addr[8], input rw_wdata[32],
    output rw_resp_valid, output rw_resp_rdata[32],
    input cw_en, input cw_data[8],
    output sw_valid, output sw_data[32], input sw_ready,

    input rb_valid, input rb_write, input rb_addr[8], input rb_wdata[32],
    output rb_resp_valid, output rb_resp_rdata[32],
    input cb_en, input cb_data[8],
    output sb_valid, output sb_data[32], input sb_ready
) {
    core_byte_off  c_off  (.clk(clk), .rst(rst))
    core_byte_word c_word (.clk(clk), .rst(rst))
    core_byte_byte c_byte (.clk(clk), .rst(rst))

    always {
        c_off.data = data_off
        c_off.reg_req.valid = ro_valid; c_off.reg_req.write = ro_write
        c_off.reg_req.addr = ro_addr;   c_off.reg_req.wdata = ro_wdata
        ro_resp_valid = c_off.reg_resp.valid; ro_resp_rdata = c_off.reg_resp.rdata
        c_off.cfg_shift.en = co_en; c_off.cfg_shift.data = co_data
        so_valid = c_off.stream_out.valid; so_data = c_off.stream_out.data
        c_off.stream_ready = so_ready

        c_word.data = data_word
        c_word.reg_req.valid = rw_valid; c_word.reg_req.write = rw_write
        c_word.reg_req.addr = rw_addr;   c_word.reg_req.wdata = rw_wdata
        rw_resp_valid = c_word.reg_resp.valid; rw_resp_rdata = c_word.reg_resp.rdata
        c_word.cfg_shift.en = cw_en; c_word.cfg_shift.data = cw_data
        sw_valid = c_word.stream_out.valid; sw_data = c_word.stream_out.data
        c_word.stream_ready = sw_ready

        c_byte.data = data_byte
        c_byte.reg_req.valid = rb_valid; c_byte.reg_req.write = rb_write
        c_byte.reg_req.addr = rb_addr;   c_byte.reg_req.wdata = rb_wdata
        rb_resp_valid = c_byte.reg_resp.valid; rb_resp_rdata = c_byte.reg_resp.rdata
        c_byte.cfg_shift.en = cb_en; c_byte.cfg_shift.data = cb_data
        sb_valid = c_byte.stream_out.valid; sb_data = c_byte.stream_out.data
        c_byte.stream_ready = sb_ready
    }
}
"#;

    // 1A: 2-bit sub-byte packing (bits 1 and 20)
    let mut mask24_sub2 = vec![false; 24];
    mask24_sub2[1] = true;
    mask24_sub2[20] = true;
    let rules24_x = vec![0u8; 24];
    let send_off_sub2 = fmt_direct_cfg_bytes(
        "shift_co",
        &encode_compactor_cfg_bytes(&rules24_x, &mask24_sub2),
    );

    // 1B: all 24 bits (3B/sample in 4B BRAM words across circular wrap), trigger on bit 7 rising (value 128)
    let mask24_all = vec![true; 24];
    let mut rules24_r7 = vec![0u8; 24];
    rules24_r7[7] = 3;
    let send_off_24b = fmt_direct_cfg_bytes(
        "shift_co",
        &encode_compactor_cfg_bytes(&rules24_r7, &mask24_all),
    );

    // 2: (ByteExact, Word) all 24 bits enabled, DontCare trigger
    let send_word_24b = fmt_direct_cfg_bytes(
        "shift_cw",
        &encode_compactor_cfg_bytes(&rules24_x, &mask24_all),
    );

    // 3: (ByteExact, Byte) all 48 bits enabled, rising edge trigger on bit 32 (byte 4 bit 0)
    let mask48_all = vec![true; 48];
    let mut rules48_r32 = vec![0u8; 48];
    rules48_r32[32] = 3;
    let send_byte_48b = fmt_direct_cfg_bytes(
        "shift_cb",
        &encode_compactor_cfg_bytes(&rules48_r32, &mask48_all),
    );

    let tb_sv = format!(
        r#"`timescale 1ns/1ps

module dbg_matrix_byte_tb;
    logic clk = 1'b0, rst = 1'b1;
    logic [23:0] data_off = 24'd0, data_word = 24'h55AA00;
    logic [47:0] data_byte = 48'h0000_1234_5678;

    logic ro_valid = 0, ro_write = 0, co_en = 0, so_ready = 0;
    logic [7:0] ro_addr = 0, co_data = 0;
    logic [31:0] ro_wdata = 0, ro_resp_rdata, so_data;
    logic ro_resp_valid, so_valid;

    logic rw_valid = 0, rw_write = 0, cw_en = 0, sw_ready = 0;
    logic [7:0] rw_addr = 0, cw_data = 0;
    logic [31:0] rw_wdata = 0, rw_resp_rdata, sw_data;
    logic rw_resp_valid, sw_valid;

    logic rb_valid = 0, rb_write = 0, cb_en = 0, sb_ready = 0;
    logic [7:0] rb_addr = 0, cb_data = 0;
    logic [31:0] rb_wdata = 0, rb_resp_rdata, sb_data;
    logic rb_resp_valid, sb_valid;

    always #5 clk = ~clk;

    dbg_matrix_byte_top dut (.*);

    task automatic write_o(input logic [7:0] addr, input logic [31:0] val);
        begin @(negedge clk); ro_valid = 1; ro_write = 1; ro_addr = addr; ro_wdata = val; @(negedge clk); ro_valid = 0; ro_write = 0; end
    endtask
    task automatic read_o(input logic [7:0] addr, output logic [31:0] val);
        begin @(negedge clk); ro_valid = 1; ro_write = 0; ro_addr = addr; @(negedge clk); ro_valid = 0; val = ro_resp_rdata; end
    endtask
    task automatic shift_co(input logic [7:0] b);
        begin @(negedge clk); co_en = 1; co_data = b; @(negedge clk); co_en = 0; end
    endtask

    task automatic write_w(input logic [7:0] addr, input logic [31:0] val);
        begin @(negedge clk); rw_valid = 1; rw_write = 1; rw_addr = addr; rw_wdata = val; @(negedge clk); rw_valid = 0; rw_write = 0; end
    endtask
    task automatic read_w(input logic [7:0] addr, output logic [31:0] val);
        begin @(negedge clk); rw_valid = 1; rw_write = 0; rw_addr = addr; @(negedge clk); rw_valid = 0; val = rw_resp_rdata; end
    endtask
    task automatic shift_cw(input logic [7:0] b);
        begin @(negedge clk); cw_en = 1; cw_data = b; @(negedge clk); cw_en = 0; end
    endtask

    task automatic write_b(input logic [7:0] addr, input logic [31:0] val);
        begin @(negedge clk); rb_valid = 1; rb_write = 1; rb_addr = addr; rb_wdata = val; @(negedge clk); rb_valid = 0; rb_write = 0; end
    endtask
    task automatic read_b(input logic [7:0] addr, output logic [31:0] val);
        begin @(negedge clk); rb_valid = 1; rb_write = 0; rb_addr = addr; @(negedge clk); rb_valid = 0; val = rb_resp_rdata; end
    endtask
    task automatic shift_cb(input logic [7:0] b);
        begin @(negedge clk); cb_en = 1; cb_data = b; @(negedge clk); cb_en = 0; end
    endtask

    logic [31:0] words_o [0:63]; integer cnt_o = 0;
    logic [31:0] words_w [0:63]; integer cnt_w = 0;
    logic [31:0] words_b [0:63]; integer cnt_b = 0;
    logic [7:0] raw_o [0:127];
    logic [7:0] raw_w [0:255];
    logic [7:0] raw_b [0:255];

    always @(posedge clk) begin
        if (!rst && so_valid && so_ready) begin words_o[cnt_o] <= so_data; cnt_o <= cnt_o + 1; end
        if (!rst && sw_valid && sw_ready) begin words_w[cnt_w] <= sw_data; cnt_w <= cnt_w + 1; end
        if (!rst && sb_valid && sb_ready) begin words_b[cnt_b] <= sb_data; cnt_b <= cnt_b + 1; end
    end

    logic pat_sub2_en = 1'b0;
    logic [15:0] cyc_sub2 = 16'd0;
    always @(posedge clk) begin
        if (rst) begin
            cyc_sub2 <= 16'd0;
        end else if (pat_sub2_en) begin
            cyc_sub2 <= cyc_sub2 + 16'd1;
            data_off <= {{3'b0, cyc_sub2[1], 18'b0, cyc_sub2[0], 1'b0}};
        end
    end

    logic [31:0] reg_val, wptr_val;
    logic [7:0] b0, b1, b2, prev_b0;
    integer i, phase, checked;

    initial begin
        repeat (5) @(negedge clk);
        rst = 1'b0;
        repeat (5) @(negedge clk);

        // =================================================================
        // 1A. (ByteExact, Off): Sub-byte packing (k_active=2 -> 4 samples/byte -> 16/word!)
        // =================================================================
        read_o(8'h14, reg_val);
        if (reg_val !== 32'h{off_caps:08X}) $error("(Byte,Off) CAPS mismatch: 0x%08x", reg_val);

        {send_off_sub2}
        write_o(8'h1C, 32'd2);  // k_active = 2 -> dbg_sub_byte_packer packs 4 samples/byte!
        write_o(8'h20, 32'd7);  // 8 x 32b words = 32 bytes = 128 samples!
        pat_sub2_en = 1'b1;
        repeat (4) @(negedge clk);
        write_o(8'h18, 32'h00000001);
        repeat (160) @(negedge clk);
        pat_sub2_en = 1'b0;
        read_o(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd3) $error("(Byte,Off) sub-byte capture did not finish");
        so_ready = 1'b1; repeat (20) @(negedge clk); so_ready = 1'b0;
        if (cnt_o !== 8) $error("(Byte,Off) sub-byte expected 8 words, got %0d", cnt_o);
        for (i = 0; i < 8; i = i + 1) begin
            if (words_o[i][7:0] !== 8'hE4 && words_o[i][7:0] !== 8'h39 &&
                words_o[i][7:0] !== 8'h4E && words_o[i][7:0] !== 8'h93)
                $error("(Byte,Off) sub-byte pattern mismatch at word[%0d]: 0x%08x", i, words_o[i]);
        end

        // =================================================================
        // 1B. (ByteExact, Off): 3-byte samples in 4-byte BRAM words across circular wrap!
        // =================================================================
        write_o(8'h18, 32'h00000004); // STOP
        cnt_o = 0;
        {send_off_24b}
        write_o(8'h1C, 32'd24); // 3 bytes/sample (does NOT divide 4-byte BRAM word!)
        write_o(8'h20, 32'd6);  // 6 post-trigger BRAM words
        write_o(8'h18, 32'h00000001); // ARM
        // Drive 160 samples so 32-word (128-byte) BRAM wraps before hitting bit 7 rising at 128
        for (i = 0; i < 160; i = i + 1) begin
            @(negedge clk);
            data_off = {{(8'hA0 + i[7:0]), (8'h50 + i[7:0]), i[7:0]}};
        end
        read_o(8'h28, reg_val);
        read_o(8'h30, wptr_val);
        if (reg_val[2:0] !== 3'd3 || reg_val[3] !== 1'b1)
            $error("(Byte,Off) 3B circular capture expected DONE+wrapped (st=0x%08x)", reg_val);
        so_ready = 1'b1; repeat (40) @(negedge clk); so_ready = 1'b0;
        if (cnt_o !== 32) $error("(Byte,Off) 3B wrap expected 32 words, got %0d", cnt_o);
        for (i = 0; i < 32; i = i + 1) begin
            raw_o[i*4 + 0] = words_o[i][7:0];
            raw_o[i*4 + 1] = words_o[i][15:8];
            raw_o[i*4 + 2] = words_o[i][23:16];
            raw_o[i*4 + 3] = words_o[i][31:24];
        end
        // Compute exact circular-wrap byte phase using the exact host ByteStreamDecoder formula:
        // oldest entry in global stream is (sample_cnt - 32) -> skip (3 - (oldest_entry*4)%3) % 3 bytes!
        phase = (3 - (((wptr_val - 32'd32) * 4) % 3)) % 3;
        checked = 0;
        prev_b0 = raw_o[phase];
        for (i = phase; i + 2 < 128; i = i + 3) begin
            b0 = raw_o[i];
            b1 = raw_o[i + 1];
            b2 = raw_o[i + 2];
            if (b1 !== (8'h50 + b0) || b2 !== (8'hA0 + b0))
                $error("(Byte,Off) 3B wrap phase=%0d corrupted at byte %0d: {{%02x,%02x,%02x}}", phase, i, b2, b1, b0);
            if (checked > 0 && b0 !== (prev_b0 + 8'd1))
                $error("(Byte,Off) 3B wrap non-monotonic sample at byte %0d: %02x -> %02x", i, prev_b0, b0);
            prev_b0 = b0;
            checked = checked + 1;
        end
        if (checked < 41) $error("(Byte,Off) expected >= 41 intact 3B samples, checked %0d", checked);

        // =================================================================
        // 2. (ByteExact, Word): dbg_delta_rle(#ENABLE_DELTA(0)) -> NO 0xC* delta tokens!
        // =================================================================
        read_w(8'h14, reg_val);
        if (reg_val !== 32'h{word_caps:08X}) $error("(Byte,Word) CAPS mismatch: 0x%08x", reg_val);
        if (reg_val[4] !== 1'b0) $error("(Byte,Word) must NOT advertise CAP_RLE_DELTA!");

        {send_word_24b}
        write_w(8'h1C, 32'd24);
        write_w(8'h20, 32'd5); // 6 BRAM words (48 bytes)
        data_word = 24'h55AA00;
        write_w(8'h18, 32'h00000011); // ARM | RLE_ENABLE
        repeat (10) @(negedge clk);   // identical cycles -> Short RLE
        for (i = 1; i <= 20; i = i + 1) begin
            @(negedge clk);
            data_word = {{16'h55AA, i[7:0]}}; // Only byte 0 changes! Must emit 0xD0 FULL, NOT 0xC1 DELTA!
        end
        repeat (16) @(negedge clk);
        read_w(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd3) $error("(Byte,Word) did not reach DONE (st=0x%08x)", reg_val);

        sw_ready = 1'b1; repeat (30) @(negedge clk); sw_ready = 1'b0;
        if (cnt_w < 12) $error("(Byte,Word) expected >= 12 x 32b words (6 x 64b entries), got %0d", cnt_w);
        for (i = 0; i < cnt_w; i = i + 1) begin
            raw_w[i*4 + 0] = words_w[i][7:0];
            raw_w[i*4 + 1] = words_w[i][15:8];
            raw_w[i*4 + 2] = words_w[i][23:16];
            raw_w[i*4 + 3] = words_w[i][31:24];
        end
        // Byte 0..3: 0xE1(trig because DontCare fires on sample 0!) + 0xE0 + 0x00,0xAA,0x55
        if (raw_w[0] !== 8'hE1 || raw_w[1] !== 8'hE0 || raw_w[2] !== 8'h00 || raw_w[3] !== 8'hAA || raw_w[4] !== 8'h55)
            $error("(Byte,Word) Page 0 start mismatch: %02x %02x %02x %02x %02x",
                raw_w[0], raw_w[1], raw_w[2], raw_w[3], raw_w[4]);
        // Byte 5: Short RLE (0xxx_xxxx) for the 9 repeats of 0x55AA00
        if (raw_w[5][7] !== 1'b0) $error("(Byte,Word) expected Short RLE at byte 5, got 0x%02x", raw_w[5]);
        // Byte 6: MUST be 0xD0 FULL (NOT 0xC1 DELTA!), followed by 0x01, 0xAA, 0x55!
        if (raw_w[6] !== 8'hD0 || raw_w[7] !== 8'h01 || raw_w[8] !== 8'hAA || raw_w[9] !== 8'h55)
            $error("(Byte,Word) expected 0xD0 FULL (ENABLE_DELTA=0) at byte 6, got %02x %02x %02x %02x",
                raw_w[6], raw_w[7], raw_w[8], raw_w[9]);

        // =================================================================
        // 3. (ByteExact, Byte): 48-bit Sparse-Byte Delta (0xC0 + 1B mask) + Page 1 Rollover!
        // =================================================================
        read_b(8'h14, reg_val);
        if (reg_val !== 32'h{byte_caps:08X}) $error("(Byte,Byte) CAPS mismatch: 0x%08x", reg_val);

        {send_byte_48b}
        write_b(8'h1C, 32'd48); // 6 active bytes (MASK_BYTES=1)
        write_b(8'h20, 32'd15); // 16 x 64b BRAM words = 2 full pages of 8 words (64 bytes/page)
        data_byte = 48'h0000_1234_5678; // byte 4 = 0x00 (bit 32 = 0)
        write_b(8'h18, 32'h00000011); // ARM | RLE_ENABLE
        @(negedge clk);
        // Change ONLY byte 4 (bits [39:32]) each cycle: e=1 raises bit 32 -> TRIGGER!
        for (i = 1; i <= 50; i = i + 1) begin
            @(negedge clk);
            data_byte = {{8'h00, i[7:0], 32'h1234_5678}};
        end
        repeat (16) @(negedge clk);
        read_b(8'h28, reg_val);
        if (reg_val[2:0] !== 3'd3) $error("(Byte,Byte) 48b capture did not reach DONE (st=0x%08x)", reg_val);

        sb_ready = 1'b1; repeat (60) @(negedge clk); sb_ready = 1'b0;
        // 16 x 64b BRAM words = 32 x 32b transport words = 128 bytes (2 pages of 64 bytes)
        if (cnt_b < 32) $error("(Byte,Byte) expected >= 32 x 32b words, got %0d", cnt_b);
        for (i = 0; i < 32; i = i + 1) begin
            raw_b[i*4 + 0] = words_b[i][7:0];
            raw_b[i*4 + 1] = words_b[i][15:8];
            raw_b[i*4 + 2] = words_b[i][23:16];
            raw_b[i*4 + 3] = words_b[i][31:24];
        end
        // Page 0 [0..6]: 0xE0 + 6 bytes of 48'h0000_1234_5678
        if (raw_b[0] !== 8'hE0 || raw_b[1] !== 8'h78 || raw_b[2] !== 8'h56 || raw_b[3] !== 8'h34 ||
            raw_b[4] !== 8'h12 || raw_b[5] !== 8'h00 || raw_b[6] !== 8'h00)
            $error("(Byte,Byte) Page 0 keyframe invalid");
        // Next token at byte 7 (may be preceded by Short RLE if initial idle cycle repeated):
        // check either byte 7 or byte 8 for 0xE1 + 0xC0 + 0x10 (byte 4 mask) + 0x01!
        if (!((raw_b[7] == 8'hE1 && raw_b[8] == 8'hC0 && raw_b[9] == 8'h10 && raw_b[10] == 8'h01) ||
              (raw_b[8] == 8'hE1 && raw_b[9] == 8'hC0 && raw_b[10] == 8'h10 && raw_b[11] == 8'h01)))
            $error("(Byte,Byte) 48b Sparse-Byte Delta + 0xE1 trigger mismatch at bytes[7..11]: %02x %02x %02x %02x %02x",
                raw_b[7], raw_b[8], raw_b[9], raw_b[10], raw_b[11]);
        // Page 1 starts cleanly at byte 64 (PAGE_WORDS=8 * RAM_BYTES=8) with Keyframe 0xE0!
        if (raw_b[64] !== 8'hE0)
            $error("(Byte,Byte) Page 1 byte 64 expected 0xE0 keyframe, got 0x%02x", raw_b[64]);
        // Verify fixed lower 4 bytes of Page 1 keyframe are intact 0x12345678
        if (raw_b[65] !== 8'h78 || raw_b[66] !== 8'h56 || raw_b[67] !== 8'h34 || raw_b[68] !== 8'h12)
            $error("(Byte,Byte) Page 1 keyframe lower bytes corrupted: %02x%02x%02x%02x",
                raw_b[68], raw_b[67], raw_b[66], raw_b[65]);

        $display("MATRIX BYTE-EXACT BUFFER TESTS PASSED (wrap3b=%0d, word_no_delta=%0dw, byte48=%0dw)",
            checked, cnt_w, cnt_b);
        $finish;
    end
endmodule
"#,
        off_caps = g_off.capabilities,
        word_caps = g_word.capabilities,
        byte_caps = g_byte.capabilities,
    );

    let out = temp_dir("dbg_matrix_byte");
    let comps = collect_sim_components(&[
        (
            FlexibleBufferMode::ByteExact,
            DebugRleMode::Off,
            SimTransport::Direct,
        ),
        (
            FlexibleBufferMode::ByteExact,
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
        "source/dbg_matrix_byte_top.luc",
        &[
            ("source/dbg_matrix_byte_top.luc", top_luc),
            ("source/core_byte_off.luc", &core_off_luc),
            ("source/core_byte_word.luc", &core_word_luc),
            ("source/core_byte_byte.luc", &core_byte_luc),
        ],
        &comps,
    );
    let tb_path = out.join("dbg_matrix_byte_tb.sv");
    fs::write(&tb_path, tb_sv).unwrap();

    run_debugger_bench(
        &out,
        &staged,
        &tb_path,
        "dbg_matrix_byte_tb",
        "MATRIX BYTE-EXACT BUFFER TESTS PASSED",
    );
    let _ = fs::remove_dir_all(out);
}
