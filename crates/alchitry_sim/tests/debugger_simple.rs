use std::{fs, path::PathBuf};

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

const DBG_TEST_TOP_LUC: &str = r#"
module dbg_test_top (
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
    dbg_core_simple core (
        #PROBE_WIDTH(16),
        #RAM_DEPTH(32),
        #SCHEMA_HASH_LO(32hCAFEBABE),
        #SCHEMA_HASH_HI(32h12345678),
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

const DBG_SIMPLE_TB_SV: &str = r#"`timescale 1ns/1ps

module dbg_simple_tb;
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

    // 100 MHz capture clock
    always #5 clk = ~clk;

    dbg_test_top dut (
        .clk(clk),
        .rst(rst),
        .data(data),
        .tck(tck),
        .tdi(tdi),
        .tdo(tdo),
        .sel(sel),
        .capture(capture),
        .shift(shift),
        .update(update),
        .jtag_reset(jtag_reset)
    );

    // Free-running counter driven on capture clock
    logic counter_en = 1'b0;
    always @(posedge clk) begin
        if (rst) begin
            data <= 16'd0;
        end else if (counter_en) begin
            data <= data + 16'd1;
        end
    end

    // JTAG shift helpers (20 MHz TCK, 50 ns period)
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
            sel = 1'b1;
            capture = 1'b1;
            shift = 1'b0;
            update = 1'b0;
            tck_pulse(1'b0, dummy);
            capture = 1'b0;
            shift = 1'b1;
        end
    endtask

    task automatic jtag_end_dr();
        logic dummy;
        begin
            shift = 1'b0;
            update = 1'b1;
            tck_pulse(1'b0, dummy);
            update = 1'b0;
            sel = 1'b0;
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

    task automatic dbg_status(output logic [7:0] status_byte);
        begin
            jtag_begin_dr();
            jtag_shift_byte(8'h00, status_byte);
            jtag_end_dr();
        end
    endtask

    task automatic dbg_flush_stream();
        logic [7:0] rx;
        integer i;
        begin
            jtag_begin_dr();
            jtag_shift_byte(8'h20, rx);
            for (i = 0; i < 5; i = i + 1) begin
                jtag_shift_byte(8'h00, rx);
            end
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
        logic [7:0] rx;
        logic [7:0] b0, b1, b2, b3;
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

    task automatic dbg_shift_cfg_6bytes(
        input logic [7:0] c0, input logic [7:0] c1, input logic [7:0] c2,
        input logic [7:0] c3, input logic [7:0] c4, input logic [7:0] c5
    );
        logic [7:0] rx;
        begin
            jtag_begin_dr();
            jtag_shift_byte(8'hC0, rx);
            jtag_shift_byte(c0, rx);
            jtag_shift_byte(c1, rx);
            jtag_shift_byte(c2, rx);
            jtag_shift_byte(c3, rx);
            jtag_shift_byte(c4, rx);
            jtag_shift_byte(c5, rx);
            jtag_end_dr();
        end
    endtask

    // Drain up to 45 words across 3 micro-frames in one continuous DR shift
    logic [31:0] captured_words [0:63];
    integer captured_count;

    task automatic dbg_read_burst_frames(input integer num_frames);
        logic [7:0] rx;
        logic [7:0] tmp_byte;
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
                if (frame_buf[0] !== 8'h5A) begin
                    $error("Frame %0d missing 0x5A sync byte (got 0x%02x)", f, frame_buf[0]);
                end
                if (frame_buf[63][3:0] !== f[3:0]) begin
                    $error("Frame %0d sequence mismatch (got %0d)", f, frame_buf[63][3:0]);
                end
                vmask = {frame_buf[62][6:0], frame_buf[61]};
                for (s = 0; s < 15; s = s + 1) begin
                    if (vmask[s]) begin
                        captured_words[captured_count] = {
                            frame_buf[1 + s*4 + 3],
                            frame_buf[1 + s*4 + 2],
                            frame_buf[1 + s*4 + 1],
                            frame_buf[1 + s*4 + 0]
                        };
                        captured_count = captured_count + 1;
                    end
                end
            end
            jtag_end_dr();
        end
    endtask

    logic [7:0] st_byte;
    logic [31:0] reg_val;
    logic [31:0] status_reg;
    logic [31:0] sample_cnt;
    logic [31:0] trig_pos;
    logic [31:0] dropped;
    logic [47:0] trig_bits;
    integer i;
    integer poll;
    logic [15:0] expected_val;

    initial begin
        // Release reset
        repeat (5) @(posedge clk);
        rst = 1'b0;
        repeat (5) @(posedge clk);

        // -----------------------------------------------------------------
        // Test 1: Discovery ROM & Alive Status
        // -----------------------------------------------------------------
        dbg_status(st_byte);
        if (st_byte[3:0] !== 4'hA) $error("Expected alive nibble 0xA, got 0x%02x", st_byte);

        dbg_read_reg(8'h00, reg_val);
        if (reg_val !== 32'h41444201) $error("MAGIC_VER mismatch: 0x%08x", reg_val);

        dbg_read_reg(8'h04, reg_val);
        if (reg_val !== 32'hCAFEBABE) $error("SCHEMA_LO mismatch: 0x%08x", reg_val);

        dbg_read_reg(8'h08, reg_val);
        if (reg_val !== 32'h12345678) $error("SCHEMA_HI mismatch: 0x%08x", reg_val);

        dbg_read_reg(8'h0C, reg_val);
        if (reg_val !== {8'h01, 12'd16, 12'd16}) $error("GEOMETRY mismatch: 0x%08x", reg_val);

        dbg_read_reg(8'h10, reg_val);
        if (reg_val !== {8'd16, 16'd32, 8'd0}) $error("RAM_INFO mismatch: 0x%08x", reg_val);

        dbg_read_reg(8'h14, reg_val);
        if (reg_val !== 32'h000000C0) $error("CAPS mismatch: 0x%08x", reg_val);

        // -----------------------------------------------------------------
        // Test 2: Circular Pre/Post Trigger Capture (Rising edge on bit 7)
        // -----------------------------------------------------------------
        // 16 signals * 3 bits = 48 bits = 6 bytes exact. Bit 7 rule = TRIG_RISE (3'd3) at [23:21].
        trig_bits = 48'd0;
        trig_bits[23:21] = 3'd3;
        dbg_shift_cfg_6bytes(
            trig_bits[7:0], trig_bits[15:8], trig_bits[23:16],
            trig_bits[31:24], trig_bits[39:32], trig_bits[47:40]
        );
        // Wait for config unroller to finish (48 capture clocks = 480 ns)
        repeat (60) @(posedge clk);

        // post_trigger_words = 10, holdoff = 0, decim_div = 0
        dbg_write_reg(8'h20, 32'h0000000A);
        dbg_write_reg(8'h24, 32'h00000000);
        dbg_write_reg(8'h18, 32'h00000001); // ARM (triggered mode)
        repeat (20) @(posedge clk);

        // Enable counter: wraps 32-entry RAM multiple times before hitting 128 (bit 7 rising)
        counter_en = 1'b1;

        status_reg = 32'd0;
        for (poll = 0; poll < 40; poll = poll + 1) begin
            repeat (10) @(posedge clk);
            dbg_read_reg(8'h28, status_reg);
            if (status_reg[2:0] == 3'd3) begin
                poll = 40;
            end
        end
        counter_en = 1'b0;

        if (status_reg[2:0] !== 3'd3) $error("Capture did not reach DONE (status=0x%08x)", status_reg);
        if (status_reg[3] !== 1'b1) $error("Expected circular buffer wrapped=1");

        dbg_read_reg(8'h30, sample_cnt);
        dbg_read_reg(8'h38, trig_pos);
        if ((sample_cnt - trig_pos) !== 32'd11) begin
            $error("Expected 10 post-trigger samples after trigger (sample_cnt=%0d trig_pos=%0d)", sample_cnt, trig_pos);
        end

        // Drain 32 words across 3 micro-frames in one burst (15 + 15 + 2)
        captured_count = 0;
        dbg_read_burst_frames(3);
        if (captured_count !== 32) begin
            $error("Expected 32 captured words, got %0d", captured_count);
        end
        // Trigger happened at data == 128, followed by 10 samples (129..138), so oldest is 138 - 31 = 107
        for (i = 0; i < 32; i = i + 1) begin
            expected_val = 16'd107 + i[15:0];
            if (captured_words[i][15:0] !== expected_val) begin
                $error("Circular sample[%0d] mismatch: got %0d, expected %0d", i, captured_words[i][15:0], expected_val);
            end
        end

        // -----------------------------------------------------------------
        // Test 3: Decimation (every 16th clock) + Force Trigger (no wrap)
        // -----------------------------------------------------------------
        dbg_write_reg(8'h18, 32'h00000004); // STOP
        dbg_flush_stream();
        rst = 1'b1;
        repeat (4) @(posedge clk);
        rst = 1'b0;
        repeat (4) @(posedge clk);

        // Set impossible trigger: bit 15 High (3'd2 at [47:45])
        trig_bits = 48'd0;
        trig_bits[47:45] = 3'd2;
        dbg_shift_cfg_6bytes(
            trig_bits[7:0], trig_bits[15:8], trig_bits[23:16],
            trig_bits[31:24], trig_bits[39:32], trig_bits[47:40]
        );
        repeat (60) @(posedge clk);

        dbg_write_reg(8'h20, 32'h00000004); // post_trigger_words = 4
        dbg_write_reg(8'h24, 32'h0000000F); // decim_div = 15 (sample every 16 clocks)
        counter_en = 1'b1;
        dbg_write_reg(8'h18, 32'h00000001); // ARM
        repeat (32) @(posedge clk);
        dbg_write_reg(8'h18, 32'h00000002); // FORCE TRIGGER
        repeat (100) @(posedge clk);
        counter_en = 1'b0;

        dbg_read_reg(8'h28, status_reg);
        if (status_reg[2:0] !== 3'd3) $error("Force trigger capture did not reach DONE");
        if (status_reg[3] !== 1'b0) $error("Expected non-wrapped partial capture");

        dbg_read_reg(8'h30, sample_cnt);
        captured_count = 0;
        dbg_read_burst_frames(2);
        if (captured_count !== sample_cnt) begin
            $error("Partial capture word count mismatch: got %0d, expected %0d", captured_count, sample_cnt);
        end
        for (i = 1; i < captured_count; i = i + 1) begin
            if (captured_words[i][15:0] !== (captured_words[i-1][15:0] + 16'd16)) begin
                $error("Decimation stride mismatch at [%0d]: %0d -> %0d", i, captured_words[i-1][15:0], captured_words[i][15:0]);
            end
        end

        // -----------------------------------------------------------------
        // Test 4: Real-Time Streaming Mode + Overflow Detection
        // -----------------------------------------------------------------
        dbg_write_reg(8'h18, 32'h00000004); // STOP
        dbg_flush_stream();

        dbg_write_reg(8'h24, 32'h0000000F); // decim_div = 15 (1 sample every 16 clocks)
        counter_en = 1'b1;
        dbg_write_reg(8'h18, 32'h00000009); // ARM + STREAM_MODE
        repeat (200) @(posedge clk);

        captured_count = 0;
        dbg_read_burst_frames(2);
        if (captured_count < 8) begin
            $error("Expected live streamed words, got %0d", captured_count);
        end
        for (i = 1; i < captured_count; i = i + 1) begin
            if (captured_words[i][15:0] !== (captured_words[i-1][15:0] + 16'd16)) begin
                $error("Streaming stride mismatch at [%0d]: %0d -> %0d", i, captured_words[i-1][15:0], captured_words[i][15:0]);
            end
        end

        // Trigger intentional overflow at full 100 MHz rate without draining
        dbg_write_reg(8'h24, 32'h00000000); // decim_div = 0
        repeat (100) @(posedge clk);
        counter_en = 1'b0;

        dbg_read_reg(8'h28, status_reg);
        dbg_read_reg(8'h3C, dropped);
        if (status_reg[4] !== 1'b1) $error("Expected overflow_seen=1 after stall");
        if (dropped == 32'd0) $error("Expected dropped_total > 0 after overflow");

        dbg_write_reg(8'h18, 32'h00000004); // STOP
        dbg_flush_stream();

        $display("ALL DEBUGGER SIMPLE TESTS PASSED");
        $finish;
    end
endmodule
"#;

#[test]
fn dbg_core_simple_and_jtag_bridge_pass_end_to_end_simulation() {
    let out = temp_dir("dbg_core_simple");
    let proj_dir = out.join("project");
    let src_dir = proj_dir.join("source");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("dbg_test_top.luc"), DBG_TEST_TOP_LUC).unwrap();

    let alp_path = proj_dir.join("dbg_test.alp");
    let alp_text = serde_json::json!({
        "template": {
            "name": "Debug Test",
            "description": "Debugger Milestone 1 simulation project",
            "boards": ["Alchitry Au"]
        },
        "project": {
            "type": "V1.3",
            "projectName": "Debug Test",
            "board": "Alchitry Au",
            "sourceFiles": [
                { "file": { "type": "DiskFile", "path": "source/dbg_test_top.luc" }, "top": true },
                { "file": { "type": "Component", "path": "Debug/dbg_defs.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_trigger_basic.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_reg_bank.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_mem_ctrl.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_core_simple.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_jtag_tap_bridge.luc" } },
                { "file": { "type": "Component", "path": "Memory/simple_dual_port_ram.v" } },
                { "file": { "type": "Component", "path": "Memory/async_fifo.luc" } },
                { "file": { "type": "Component", "path": "Miscellaneous/pipeline.luc" } }
            ],
            "constraintFiles": []
        }
    })
    .to_string();
    fs::write(&alp_path, &alp_text).unwrap();

    let mut workspace = Workspace::new();
    workspace.load_project(&alp_path, alp_text, &ComponentLibrary::default());

    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    let tb_path = out.join("dbg_simple_tb.sv");
    fs::write(&tb_path, DBG_SIMPLE_TB_SV).unwrap();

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
            assert!(
                report.output.contains("ALL DEBUGGER SIMPLE TESTS PASSED"),
                "Missing pass marker on {sim:?}:\n{}",
                report.output
            );
        }
    } else {
        // Fall back to system iverilog / verilator if present on PATH
        let sv_files: Vec<PathBuf> = staged.sources.clone();
        if let Ok(iverilog_out) = std::process::Command::new("iverilog")
            .arg("-g2012")
            .arg("-s")
            .arg("dbg_simple_tb")
            .arg("-o")
            .arg(out.join("dbg_simple_tb.vvp"))
            .args(&sv_files)
            .arg(&tb_path)
            .output()
        {
            assert!(
                iverilog_out.status.success(),
                "iverilog compile failed:\n{}\n{}",
                String::from_utf8_lossy(&iverilog_out.stdout),
                String::from_utf8_lossy(&iverilog_out.stderr)
            );
            let vvp_out = std::process::Command::new("vvp")
                .arg(out.join("dbg_simple_tb.vvp"))
                .output()
                .expect("failed to execute vvp");
            let stdout = String::from_utf8_lossy(&vvp_out.stdout);
            let stderr = String::from_utf8_lossy(&vvp_out.stderr);
            assert!(
                vvp_out.status.success()
                    && !stdout.contains("ERROR")
                    && !stderr.contains("ERROR")
                    && stdout.contains("ALL DEBUGGER SIMPLE TESTS PASSED"),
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
            .arg("--top-module")
            .arg("dbg_simple_tb")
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
            let sim_out = std::process::Command::new(out.join("verilator_obj/Vdbg_simple_tb"))
                .output()
                .expect("failed to execute Verilator binary");
            let stdout = String::from_utf8_lossy(&sim_out.stdout);
            let stderr = String::from_utf8_lossy(&sim_out.stderr);
            assert!(
                sim_out.status.success()
                    && !stdout.contains("%Error")
                    && !stderr.contains("%Error")
                    && stdout.contains("ALL DEBUGGER SIMPLE TESTS PASSED"),
                "verilator simulation failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
    }

    let _ = fs::remove_dir_all(out);
}
