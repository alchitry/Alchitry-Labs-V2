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

// Use 16 MHz / 2 Mbaud -> CLK_PER_BIT = 8 cycles (fast simulation, valid BAUD <= CLK_FREQ/4)
const DBG_UART_TOP_LUC: &str = r#"
module dbg_uart_top (
    input clk,
    input rst,
    input data[16],
    input rx,
    output tx
) {
    dbg_core_simple core (
        #PROBE_WIDTH(16),
        #RAM_DEPTH(32),
        #SCHEMA_HASH_LO(32hBEEFCAFE),
        #SCHEMA_HASH_HI(32h87654321),
        .clk(clk),
        .rst(rst)
    )

    dbg_transport_uart transport (
        #CLK_FREQ(16_000_000),
        #BAUD(2_000_000),
        .clk(clk),
        .rst(rst),
        .rx(rx)
    )

    always {
        core.data = data
        tx = transport.tx

        core.reg_req = transport.reg_req
        transport.reg_resp = core.reg_resp
        core.cfg_shift = transport.cfg_shift
        transport.stream_out = core.stream_out
        core.stream_ready = transport.stream_ready
    }
}
"#;

const DBG_UART_TB_SV: &str = r#"`timescale 1ns/1ps

module dbg_uart_tb;
    logic clk = 1'b0;
    logic rst = 1'b1;
    logic [15:0] data = 16'd0;
    logic rx = 1'b1;
    logic tx;

    // 10 ns clock period (simulates 16 MHz / 2 Mbaud -> 8 clocks per UART bit)
    always #5 clk = ~clk;

    dbg_uart_top dut (
        .clk(clk),
        .rst(rst),
        .data(data),
        .rx(rx),
        .tx(tx)
    );

    logic counter_en = 1'b0;
    always @(posedge clk) begin
        if (rst) begin
            data <= 16'd0;
        end else if (counter_en) begin
            data <= data + 16'd1;
        end
    end

    localparam int CLKS_PER_BIT = 8;

    task automatic uart_send_byte(input logic [7:0] b);
        int i;
        begin
            rx = 1'b0; // start bit
            repeat (CLKS_PER_BIT) @(posedge clk);
            for (i = 0; i < 8; i = i + 1) begin
                rx = b[i];
                repeat (CLKS_PER_BIT) @(posedge clk);
            end
            rx = 1'b1; // stop bit
            repeat (CLKS_PER_BIT + 2) @(posedge clk);
        end
    endtask

    task automatic uart_send_last_byte(input logic [7:0] b);
        int i;
        begin
            rx = 1'b0; // start bit
            repeat (CLKS_PER_BIT) @(posedge clk);
            for (i = 0; i < 8; i = i + 1) begin
                rx = b[i];
                repeat (CLKS_PER_BIT) @(posedge clk);
            end
            rx = 1'b1; // stop bit stays high while receiving reply
        end
    endtask

    task automatic uart_recv_byte(output logic [7:0] b);
        int i;
        int guard;
        begin
            guard = 0;
            while (tx !== 1'b0 && guard < 2000) begin
                @(posedge clk);
                guard = guard + 1;
            end
            if (tx !== 1'b0) begin
                $display("FAIL: UART RX timeout waiting for start bit");
                $fatal(1);
            end
            // Sample in the middle of each data bit (start bit already 1 clk in)
            repeat (CLKS_PER_BIT + (CLKS_PER_BIT / 2) - 1) @(posedge clk);
            for (i = 0; i < 8; i = i + 1) begin
                b[i] = tx;
                if (i < 7) begin
                    repeat (CLKS_PER_BIT) @(posedge clk);
                end
            end
            // Wait into stop bit so tx returns high before next byte search
            repeat (CLKS_PER_BIT) @(posedge clk);
        end
    endtask

    task automatic uart_status(output logic [7:0] st);
        begin
            uart_send_last_byte(8'h00);
            uart_recv_byte(st);
        end
    endtask

    task automatic uart_read_reg(input logic [7:0] addr, output logic [31:0] val);
        logic [7:0] b0, b1, b2, b3;
        begin
            uart_send_byte(8'h40);
            uart_send_last_byte(addr);
            uart_recv_byte(b0);
            uart_recv_byte(b1);
            uart_recv_byte(b2);
            uart_recv_byte(b3);
            val = {b3, b2, b1, b0};
        end
    endtask

    task automatic uart_write_reg(input logic [7:0] addr, input logic [31:0] val);
        logic [7:0] ack;
        begin
            uart_send_byte(8'h80);
            uart_send_byte(addr);
            uart_send_byte(val[7:0]);
            uart_send_byte(val[15:8]);
            uart_send_byte(val[23:16]);
            uart_send_last_byte(val[31:24]);
            uart_recv_byte(ack);
            if (ack[3:0] !== 4'hA) begin
                $display("FAIL: write_reg ack nibble mismatch: 0x%02X", ack);
                $fatal(1);
            end
        end
    endtask

    task automatic uart_shift_cfg_6bytes(input logic [47:0] bits_le);
        logic [7:0] ack;
        int i;
        begin
            uart_send_byte(8'hC0);
            uart_send_byte(8'd6); // len_lo = 6 bytes (48 bits for 16 signals * 3b)
            uart_send_byte(8'd0); // len_hi = 0
            for (i = 0; i < 5; i = i + 1) begin
                uart_send_byte(bits_le[i*8 +: 8]);
            end
            uart_send_last_byte(bits_le[40 +: 8]);
            uart_recv_byte(ack);
            if (ack[3:0] !== 4'hA) begin
                $display("FAIL: shift_cfg ack nibble mismatch: 0x%02X", ack);
                $fatal(1);
            end
        end
    endtask

    logic [7:0] st;
    logic [31:0] magic, schema_lo, geom, status_reg, trig_pos;
    logic [7:0] frame[0:63];
    logic [7:0] tmp_byte;
    logic [31:0] words[0:63];
    int total_words;
    int f, b, s;
    logic [14:0] vmask;
    logic [47:0] trig_bits;

    initial begin
        repeat (10) @(posedge clk);
        rst = 1'b0;
        repeat (10) @(posedge clk);

        // 1. Check status alive nibble
        uart_status(st);
        if (st[3:0] !== 4'hA) begin
            $display("FAIL: unexpected UART status byte 0x%02X", st);
            $fatal(1);
        end

        // 2. Read Discovery ROM over UART
        uart_read_reg(8'h00, magic);
        if (magic !== 32'h41444201) begin
            $display("FAIL: magic mismatch 0x%08X", magic);
            $fatal(1);
        end
        uart_read_reg(8'h04, schema_lo);
        if (schema_lo !== 32'hBEEFCAFE) begin
            $display("FAIL: schema_lo mismatch 0x%08X", schema_lo);
            $fatal(1);
        end
        uart_read_reg(8'h0C, geom);
        if (geom[31:24] !== 8'h01 || geom[11:0] !== 12'd16) begin
            $display("FAIL: geometry mismatch 0x%08X", geom);
            $fatal(1);
        end

        // 3. Configure trigger: bit 5 rising edge (code 3'd3 at bits [17:15], fires at data==32)
        trig_bits = 48'd0;
        trig_bits[17:15] = 3'd3;
        uart_shift_cfg_6bytes(trig_bits);

        // Post-trigger depth = 12 samples -> 20 pre-trigger + 12 post-trigger = data 12..43
        uart_write_reg(8'h20, 32'd12);

        // 4. Arm capture and start counter
        uart_write_reg(8'h18, 32'h00000001);
        counter_en = 1'b1;

        // Wait enough cycles for counter to pass 32 + 12 post-trigger samples
        repeat (80) @(posedge clk);
        counter_en = 1'b0;

        uart_status(st);
        if (st[6:4] !== 3'd3) begin
            $display("FAIL: expected DONE state (3), got status 0x%02X", st);
            $fatal(1);
        end

        uart_read_reg(8'h28, status_reg);
        uart_read_reg(8'h38, trig_pos);
        if (status_reg[31:16] !== 16'd32) begin
            $display("FAIL: expected 32 captured words, got %0d", status_reg[31:16]);
            $fatal(1);
        end

        // 5. Stream 3 micro-frames (45 slots >= 32 words) over UART
        uart_send_byte(8'hE0);
        uart_send_last_byte(8'd3);

        total_words = 0;
        for (f = 0; f < 3; f = f + 1) begin
            for (b = 0; b < 64; b = b + 1) begin
                uart_recv_byte(tmp_byte);
                frame[b] = tmp_byte;
            end
            if (frame[0] !== 8'h5A) begin
                $display("FAIL: frame %0d sync mismatch: 0x%02X", f, frame[0]);
                $fatal(1);
            end
            vmask = {frame[62][6:0], frame[61]};
            for (s = 0; s < 15; s = s + 1) begin
                if (vmask[s]) begin
                    words[total_words] = {
                        frame[1 + s*4 + 3],
                        frame[1 + s*4 + 2],
                        frame[1 + s*4 + 1],
                        frame[1 + s*4 + 0]
                    };
                    total_words = total_words + 1;
                end
            end
        end

        if (total_words !== 32) begin
            $display("FAIL: expected 32 streamed words over UART, got %0d", total_words);
            $fatal(1);
        end

        // Verify strictly consecutive incrementing samples
        for (s = 1; s < 32; s = s + 1) begin
            if (words[s][15:0] !== (words[s-1][15:0] + 16'd1)) begin
                $display("FAIL: non-consecutive sample at %0d: prev=%0d cur=%0d",
                    s, words[s-1][15:0], words[s][15:0]);
                $fatal(1);
            end
        end

        $display("PASS: UART transport Simple debugger end-to-end verified (%0d words, trig_pos=%0d)",
            total_words, trig_pos);
        $finish;
    end
endmodule
"#;

#[test]
fn debugger_uart_transport_end_to_end() {
    let out = temp_dir("uart");
    let source_dir = out.join("source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join("dbg_uart_top.luc"), DBG_UART_TOP_LUC).unwrap();

    let alp_path = out.join("dbg_uart.alp");
    let alp_text = serde_json::json!({
        "project": {
            "type": "V1.4",
            "projectName": "DebuggerUartTest",
            "board": "Alchitry Cu",
            "sourceFiles": [
                { "file": { "type": "DiskFile", "path": "source/dbg_uart_top.luc" }, "top": true },
                { "file": { "type": "Component", "path": "Debug/dbg_defs.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_trigger_basic.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_reg_bank.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_mem_ctrl.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_core_simple.luc" } },
                { "file": { "type": "Component", "path": "Debug/dbg_transport_uart.luc" } },
                { "file": { "type": "Component", "path": "Interfaces/uart_rx.luc" } },
                { "file": { "type": "Component", "path": "Interfaces/uart_tx.luc" } },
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
    let tb_path = out.join("dbg_uart_tb.sv");
    fs::write(&tb_path, DBG_UART_TB_SV).unwrap();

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
                report
                    .output
                    .contains("PASS: UART transport Simple debugger"),
                "Missing pass marker on {sim:?}:\n{}",
                report.output
            );
        }
    } else {
        let sv_files: Vec<PathBuf> = staged.sources.clone();
        if let Ok(iverilog_out) = std::process::Command::new("iverilog")
            .arg("-g2012")
            .arg("-s")
            .arg("dbg_uart_tb")
            .arg("-o")
            .arg(out.join("dbg_uart_tb.vvp"))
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
                .arg(out.join("dbg_uart_tb.vvp"))
                .output()
                .expect("failed to execute vvp");
            let stdout = String::from_utf8_lossy(&vvp_out.stdout);
            let stderr = String::from_utf8_lossy(&vvp_out.stderr);
            assert!(
                vvp_out.status.success()
                    && !stdout.contains("FAIL:")
                    && stdout.contains("PASS: UART transport Simple debugger"),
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
            .arg("dbg_uart_tb")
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
            let sim_out = std::process::Command::new(out.join("verilator_obj/Vdbg_uart_tb"))
                .output()
                .expect("failed to execute Verilator binary");
            let stdout = String::from_utf8_lossy(&sim_out.stdout);
            let stderr = String::from_utf8_lossy(&sim_out.stderr);
            assert!(
                sim_out.status.success()
                    && !stdout.contains("FAIL:")
                    && !stdout.contains("%Error")
                    && !stderr.contains("%Error")
                    && stdout.contains("PASS: UART transport Simple debugger"),
                "verilator simulation failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
    }

    let _ = fs::remove_dir_all(out);
}
