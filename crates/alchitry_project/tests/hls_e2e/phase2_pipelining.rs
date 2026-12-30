use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use alchitry_boards::Board;
use alchitry_diagnostics::Severity;
use alchitry_project::{FileRole, Workspace};
use alchitry_toolchain::{Profile, Tool, Toolchain};
use lucid_sv::{BottleneckKind, ScheduleKind};

struct TempDir(PathBuf);

impl TempDir {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tempdir() -> std::io::Result<TempDir> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("alchitry_hls_p2_{}_{}", std::process::id(), id));
    std::fs::create_dir_all(&path)?;
    Ok(TempDir(path))
}

fn tool_command(tool: Tool, required_profile: Profile, fallback_bin: &str) -> Option<Command> {
    if let Ok(toolchain) = Toolchain::locate() {
        if toolchain.has(required_profile) {
            return Some(toolchain.command(tool));
        }
        let host_supports_profile =
            alchitry_toolchain::supported_profiles(toolchain.platform.platform)
                .is_ok_and(|profiles| profiles.contains(&required_profile));
        if host_supports_profile && std::env::var_os("ALCHITRY_REQUIRE_TOOLCHAIN").is_some() {
            panic!(
                "installed toolchain is missing the `{required_profile}` profile required for `{fallback_bin}`"
            );
        }
        return None;
    } else if std::env::var_os("ALCHITRY_REQUIRE_TOOLCHAIN").is_some() {
        panic!("required toolchain is missing (ALCHITRY_REQUIRE_TOOLCHAIN is set)");
    }
    let check_arg = if matches!(tool, Tool::Verilator) {
        "--version"
    } else {
        "-V"
    };
    if Command::new(fallback_bin)
        .arg(check_arg)
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return Some(Command::new(fallback_bin));
    }
    None
}

fn write_translation(dir: &Path, files: &[lucid_sv::SvFile]) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(files.len());
    for file in files {
        let p = dir.join(&file.name);
        std::fs::write(&p, &file.text).expect("write generated SV file");
        paths.push(p);
    }
    paths
}

fn assert_no_errors(ws: &mut Workspace) {
    let diags = ws.diagnostics();
    let errs: Vec<_> = diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(
        errs.is_empty(),
        "expected zero analysis errors, got: {errs:#?}"
    );
}

fn run_iverilog(dir: &Path, sv_files: &[PathBuf], tb_path: &Path) -> String {
    let Some(mut cmd) = tool_command(Tool::Iverilog, Profile::Sim, "iverilog") else {
        return String::new();
    };
    let Some(mut vvp) = tool_command(Tool::Vvp, Profile::Sim, "vvp") else {
        return String::new();
    };
    let sim_bin = dir.join("sim.vvp");
    cmd.arg("-g2012").arg("-o").arg(&sim_bin);
    for f in sv_files {
        cmd.arg(f);
    }
    cmd.arg(tb_path);
    let out = cmd.output().expect("spawn iverilog");
    assert!(
        out.status.success(),
        "iverilog failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let run = vvp.arg(&sim_bin).output().expect("spawn vvp");
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    let stderr = String::from_utf8_lossy(&run.stderr).to_string();
    assert!(
        run.status.success(),
        "vvp failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("PASS"),
        "expected PASS in vvp output:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stdout.contains("FAIL"),
        "unexpected FAIL in vvp output:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    stdout
}

fn run_verilator_lint(sv_files: &[PathBuf], top: &str) {
    let Some(mut cmd) = tool_command(Tool::Verilator, Profile::Sim, "verilator") else {
        return;
    };
    cmd.arg("--lint-only")
        .arg("--sv")
        .arg("--top-module")
        .arg(top)
        .arg("-Wno-DECLFILENAME")
        .arg("-Wno-UNUSEDSIGNAL")
        .arg("-Wno-UNUSEDPARAM")
        .arg("-Wno-WIDTHEXPAND")
        .arg("-Wno-WIDTHTRUNC");
    for f in sv_files {
        cmd.arg(f);
    }
    let out = cmd.output().expect("spawn verilator");
    assert!(
        out.status.success(),
        "verilator lint failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn run_yosys_synth(sv_files: &[PathBuf], top: &str, synth_cmd: &str) {
    let profile = if synth_cmd.contains("xilinx") {
        Profile::Artix7
    } else {
        Profile::Ice40
    };
    let Some(mut cmd) = tool_command(Tool::Yosys, profile, "yosys") else {
        return;
    };
    let mut script = String::new();
    for f in sv_files {
        let path = f.to_string_lossy().replace('\\', "/");
        script.push_str(&format!("read_verilog -sv \"{path}\"; "));
    }
    script.push_str(&format!("{synth_cmd} -top {top}; stat"));
    let out = cmd
        .arg("-q")
        .arg("-p")
        .arg(&script)
        .output()
        .expect("spawn yosys");
    assert!(
        out.status.success(),
        "yosys ({synth_cmd}) failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn run_yosys_elab(sv_files: &[PathBuf], top: &str) {
    let Some(mut cmd) = tool_command(Tool::Yosys, Profile::Ice40, "yosys") else {
        return;
    };
    let mut script = String::new();
    for f in sv_files {
        let path = f.to_string_lossy().replace('\\', "/");
        script.push_str(&format!("read_verilog -sv \"{path}\"; "));
    }
    script.push_str(&format!("hierarchy -check -top {top}; proc; check; stat"));
    let out = cmd
        .arg("-q")
        .arg("-p")
        .arg(&script)
        .output()
        .expect("spawn yosys");
    assert!(
        out.status.success(),
        "yosys elaboration failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn streaming_pipeline_ii1_throughput_and_skid_buffer_backpressure() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Au));
    ws.set_top(Some("mac_pipe".to_owned()));
    ws.upsert_file(
        "source/mac_pipe.luc",
        r#"
#[backpressure]
hls pipeline mac_pipe (
    input a[16],
    input b[16],
    input c[16],
    output y[32]
) {
    y = a * b + c
}
"#,
        FileRole::Source,
    )
    .unwrap();

    assert_no_errors(&mut ws);
    let translated = ws.translate();
    assert!(
        translated.diagnostics.is_empty(),
        "translation errors: {:#?}",
        translated.diagnostics
    );

    let report = translated
        .hls_reports
        .iter()
        .find(|r| r.module_name == "mac_pipe")
        .expect("expected ScheduleReport for mac_pipe");
    assert_eq!(report.kind, ScheduleKind::Pipeline { backpressure: true });
    assert_eq!(report.achieved_ii, 1);
    assert!(report.stage_count >= 4);

    let dir = tempdir().unwrap();
    let sv_files = write_translation(dir.path(), &translated.files);
    let tb = dir.path().join("tb.sv");
    std::fs::write(
        &tb,
        r#"
`timescale 1ns/1ps
module tb;
    logic clk = 0;
    logic rst = 1;
    logic in_valid = 0, in_ready;
    logic out_valid, out_ready = 1;
    logic [15:0] a = 0, b = 0, c = 0;
    logic [31:0] y;

    always #5 clk = ~clk;

    mac_pipe dut (.*);

    localparam int TOTAL = 24;
    int sent = 0;
    int recvd = 0;
    int saw_stall_backpressure = 0;
    int consecutive_outputs = 0;
    int max_consecutive_outputs = 0;

    function automatic logic [31:0] expected_val(input int idx);
        logic [15:0] va, vb, vc;
        va = 16'(idx + 2);
        vb = 16'(idx * 3 + 1);
        vc = 16'(idx + 10);
        return {16'd0, va} * {16'd0, vb} + {16'd0, vc};
    endfunction

    initial begin
        int cyc;
        repeat (3) @(negedge clk);
        rst = 0;

        for (cyc = 0; cyc < 120 && recvd < TOTAL; cyc++) begin
            // Drive inputs on negedge; verify handshakes at posedge.
            @(negedge clk);
            if (sent < TOTAL) begin
                in_valid = 1'b1;
                a = 16'(sent + 2);
                b = 16'(sent * 3 + 1);
                c = 16'(sent + 10);
            end else begin
                in_valid = 1'b0;
                a = 0; b = 0; c = 0;
            end

            // Backpressure stress pattern:
            //   cycles 0..11:  out_ready = 1 (measure full II=1 streaming!)
            //   cycles 12..17: out_ready = 0 (6-cycle stall filling skid buffer!)
            //   cycles 18..35: out_ready toggles every cycle (1, 0, 1, 0...)
            //   cycles 36+:    out_ready = 1 (drain remaining tokens)
            if (cyc < 12) begin
                out_ready = 1'b1;
            end else if (cyc < 18) begin
                out_ready = 1'b0;
            end else if (cyc < 36) begin
                out_ready = (cyc % 2 == 0) ? 1'b1 : 1'b0;
            end else begin
                out_ready = 1'b1;
            end

            @(posedge clk);
            #1;
            if (!in_ready) begin
                saw_stall_backpressure = 1;
            end
            if (in_valid && in_ready) begin
                sent++;
            end
            if (out_valid && out_ready) begin
                logic [31:0] exp;
                exp = expected_val(recvd);
                if (y !== exp) begin
                    $display("FAIL token %0d: got %0d expected %0d (cyc=%0d)", recvd, y, exp, cyc);
                    $finish;
                end
                recvd++;
                consecutive_outputs++;
                if (consecutive_outputs > max_consecutive_outputs) begin
                    max_consecutive_outputs = consecutive_outputs;
                end
            end else if (cyc < 12) begin
                consecutive_outputs = 0;
            end
        end

        if (recvd != TOTAL) begin
            $display("FAIL received only %0d of %0d tokens", recvd, TOTAL);
            $finish;
        end
        if (!saw_stall_backpressure) begin
            $display("FAIL skid buffer never asserted backpressure (in_ready=0) during 6-cycle stall");
            $finish;
        end
        if (max_consecutive_outputs < 6) begin
            $display("FAIL expected II=1 consecutive streaming outputs (>=6), got %0d", max_consecutive_outputs);
            $finish;
        end
        $display("PASS max_consec=%0d", max_consecutive_outputs);
        $finish;
    end
endmodule
"#,
    )
    .unwrap();

    std::thread::scope(|s| {
        s.spawn(|| run_iverilog(dir.path(), &sv_files, &tb));
        s.spawn(|| run_verilator_lint(&sv_files, "mac_pipe"));
        s.spawn(|| run_yosys_synth(&sv_files, "mac_pipe", "synth_ice40"));
        s.spawn(|| run_yosys_synth(&sv_files, "mac_pipe", "synth_xilinx -family xc7"));
    });
}

#[test]
fn pipeline_for_dot_product_speedup_and_short_trip_counts() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Au));
    ws.upsert_file(
        "source/dots.luc",
        r#"
hls module dot_seq #(
    N = 16 : N > 0
) (
    mem a[N][16],
    mem b[N][16],
    output acc[32]
) {
    var sum[32] = 0
    for (i, N) {
        sum = sum + a[i] * b[i]
    }
    acc = sum
}

hls module dot_pipe #(
    N = 16 : N > 0
) (
    mem a[N][16],
    mem b[N][16],
    output acc[32]
) {
    var sum[32] = 0
    pipeline for (i, N) {
        sum = sum + a[i] * b[i]
    }
    acc = sum
}

module top (
    input clk,
    input rst,
    input start16,
    output done_seq,
    output acc_seq[32],
    output done_pipe,
    output acc_pipe[32],
    output a_s_addr[4],
    input a_s_rdata[16],
    output b_s_addr[4],
    input b_s_rdata[16],
    output a_p_addr[4],
    input a_p_rdata[16],
    output b_p_addr[4],
    input b_p_rdata[16],
    input start1,
    output done1,
    output acc1[32],
    output a1_addr[1],
    input a1_rdata[16],
    output b1_addr[1],
    input b1_rdata[16],
    input start3,
    output done3,
    output acc3[32],
    output a3_addr[2],
    input a3_rdata[16],
    output b3_addr[2],
    input b3_rdata[16]
) {
    dot_seq ds (#N(16), .clk(clk), .rst(rst), .start(start16), .a_rdata(a_s_rdata), .b_rdata(b_s_rdata))
    dot_pipe dp (#N(16), .clk(clk), .rst(rst), .start(start16), .a_rdata(a_p_rdata), .b_rdata(b_p_rdata))
    dot_pipe dp1 (#N(1), .clk(clk), .rst(rst), .start(start1), .a_rdata(a1_rdata), .b_rdata(b1_rdata))
    dot_pipe dp3 (#N(3), .clk(clk), .rst(rst), .start(start3), .a_rdata(a3_rdata), .b_rdata(b3_rdata))

    always {
        done_seq = ds.done
        acc_seq = ds.acc
        a_s_addr = ds.a_addr
        b_s_addr = ds.b_addr
        done_pipe = dp.done
        acc_pipe = dp.acc
        a_p_addr = dp.a_addr
        b_p_addr = dp.b_addr
        done1 = dp1.done
        acc1 = dp1.acc
        a1_addr = dp1.a_addr
        b1_addr = dp1.b_addr
        done3 = dp3.done
        acc3 = dp3.acc
        a3_addr = dp3.a_addr
        b3_addr = dp3.b_addr
    }
}
"#,
        FileRole::Source,
    )
    .unwrap();
    ws.set_top(Some("top".to_owned()));

    assert_no_errors(&mut ws);
    let translated = ws.translate();
    assert!(
        translated.diagnostics.is_empty(),
        "translation errors: {:#?}",
        translated.diagnostics
    );

    // Every `dot_pipe` specialization should report an II = 1 PipelineFor schedule!
    let pf_reports: Vec<_> = translated
        .hls_reports
        .iter()
        .filter(|r| matches!(r.kind, ScheduleKind::PipelineFor { .. }))
        .collect();
    assert_eq!(
        pf_reports.len(),
        3,
        "expected 3 pipeline-for reports (N=16, 1, 3)"
    );
    for r in &pf_reports {
        assert_eq!(
            r.achieved_ii, 1,
            "expected II=1 for {}: {r:?}",
            r.module_name
        );
    }

    let dir = tempdir().unwrap();
    let sv_files = write_translation(dir.path(), &translated.files);
    let tb = dir.path().join("tb.sv");
    std::fs::write(
        &tb,
        r#"
`timescale 1ns/1ps
module tb;
    logic clk = 0;
    logic rst = 1;
    logic start16 = 0, done_seq, done_pipe;
    logic [31:0] acc_seq, acc_pipe;
    logic [3:0] a_s_addr, b_s_addr, a_p_addr, b_p_addr;
    logic [15:0] a_s_rdata, b_s_rdata, a_p_rdata, b_p_rdata;
    logic start1 = 0, done1;
    logic [31:0] acc1;
    logic a1_addr, b1_addr;
    logic [15:0] a1_rdata, b1_rdata;
    logic start3 = 0, done3;
    logic [31:0] acc3;
    logic [1:0] a3_addr, b3_addr;
    logic [15:0] a3_rdata, b3_rdata;

    always #5 clk = ~clk;

    logic [15:0] mem_a [0:15];
    logic [15:0] mem_b [0:15];

    always_ff @(posedge clk) begin
        a_s_rdata <= mem_a[a_s_addr];
        b_s_rdata <= mem_b[b_s_addr];
        a_p_rdata <= mem_a[a_p_addr];
        b_p_rdata <= mem_b[b_p_addr];
        a1_rdata  <= mem_a[{3'd0, a1_addr}];
        b1_rdata  <= mem_b[{3'd0, b1_addr}];
        a3_rdata  <= mem_a[{2'd0, a3_addr}];
        b3_rdata  <= mem_b[{2'd0, b3_addr}];
    end

    top dut (.*);

    initial begin
        int k, cyc, cyc_seq, cyc_pipe;
        logic [31:0] exp16, exp1, exp3;
        exp16 = 0;
        for (k = 0; k < 16; k++) begin
            mem_a[k] = 16'(k + 1);
            mem_b[k] = 16'(k * 2 + 3);
            exp16 += 32'(k + 1) * 32'(k * 2 + 3);
        end
        exp1 = 32'(mem_a[0]) * 32'(mem_b[0]);
        exp3 = 32'(mem_a[0]) * 32'(mem_b[0]) + 32'(mem_a[1]) * 32'(mem_b[1]) + 32'(mem_a[2]) * 32'(mem_b[2]);

        repeat (3) @(negedge clk);
        rst = 0;

        // 1. Race sequential vs pipelined dot product (N = 16)
        @(negedge clk);
        start16 = 1;
        @(negedge clk);
        start16 = 0;
        cyc = 0; cyc_seq = -1; cyc_pipe = -1;
        while ((cyc_seq < 0 || cyc_pipe < 0) && cyc < 400) begin
            @(negedge clk);
            cyc++;
            if (done_pipe && cyc_pipe < 0) cyc_pipe = cyc;
            if (done_seq && cyc_seq < 0) cyc_seq = cyc;
        end
        if (cyc_pipe < 0 || cyc_seq < 0) begin
            $display("FAIL timeout cyc_pipe=%0d cyc_seq=%0d", cyc_pipe, cyc_seq);
            $finish;
        end
        if (acc_pipe !== exp16 || acc_seq !== exp16) begin
            $display("FAIL N=16 acc_pipe=%0d acc_seq=%0d exp=%0d", acc_pipe, acc_seq, exp16);
            $finish;
        end
        if (cyc_pipe * 3 >= cyc_seq) begin
            $display("FAIL expected >=3x cycle speedup: cyc_pipe=%0d vs cyc_seq=%0d", cyc_pipe, cyc_seq);
            $finish;
        end

        // 2. Short trip counts (N = 1 and N = 3, both < stage_count!)
        @(negedge clk);
        start1 = 1; start3 = 1;
        @(negedge clk);
        start1 = 0; start3 = 0;
        cyc = 0;
        while ((!done1 || !done3) && cyc < 100) begin
            @(negedge clk);
            cyc++;
            if (done1 && acc1 !== exp1) begin
                $display("FAIL N=1 acc1=%0d exp=%0d", acc1, exp1);
                $finish;
            end
            if (done3 && acc3 !== exp3) begin
                $display("FAIL N=3 acc3=%0d exp=%0d", acc3, exp3);
                $finish;
            end
        end
        if (acc1 !== exp1 || acc3 !== exp3) begin
            $display("FAIL short trip final acc1=%0d (exp %0d), acc3=%0d (exp %0d)", acc1, exp1, acc3, exp3);
            $finish;
        end

        $display("PASS cyc_pipe=%0d cyc_seq=%0d", cyc_pipe, cyc_seq);
        $finish;
    end
endmodule
"#,
    )
    .unwrap();

    std::thread::scope(|s| {
        s.spawn(|| run_iverilog(dir.path(), &sv_files, &tb));
        s.spawn(|| run_verilator_lint(&sv_files, "top"));
        // Target-specific Cu/Au Yosys synthesis of pipelined dot_product is verified in
        // `hls_e2e::end_to_end` (with full Xilinx `abc9` techmapping covered on GCD and `mac_pipe`);
        // elaborate all 4 comparison instances here without techmapping 4x 16x16 MACs twice.
        s.spawn(|| run_yosys_elab(&sv_files, "top"));
    });
}

#[test]
fn pipeline_for_single_port_mem_ii2_resource_sharing() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Au));
    ws.set_top(Some("pair_sum".to_owned()));
    ws.upsert_file(
        "source/pair_sum.luc",
        r#"
hls module pair_sum (
    mem a[8][16],
    output total[32]
) {
    var acc[32] = 0
    pipeline for (i, 6) {
        acc = acc + a[i] + a[i + 1]
    }
    total = acc
}
"#,
        FileRole::Source,
    )
    .unwrap();

    assert_no_errors(&mut ws);
    let translated = ws.translate();
    assert!(
        translated.diagnostics.is_empty(),
        "translation errors: {:#?}",
        translated.diagnostics
    );

    let report = translated
        .hls_reports
        .iter()
        .find(|r| matches!(r.kind, ScheduleKind::PipelineFor { .. }))
        .expect("expected PipelineFor ScheduleReport for pair_sum");
    assert_eq!(report.res_mii, 2);
    assert_eq!(report.achieved_ii, 2);
    assert!(
        report.bottlenecks.iter().any(|b| matches!(
            &b.kind,
            BottleneckKind::MemoryPort { mem, accesses } if mem == "a" && *accesses == 2
        )),
        "expected MemoryPort bottleneck on 'a', got: {:?}",
        report.bottlenecks
    );

    let dir = tempdir().unwrap();
    let sv_files = write_translation(dir.path(), &translated.files);
    let tb = dir.path().join("tb.sv");
    std::fs::write(
        &tb,
        r#"
`timescale 1ns/1ps
module tb;
    logic clk = 0;
    logic rst = 1;
    logic start = 0, done, busy;
    logic [2:0] a_addr;
    logic [15:0] a_rdata, a_wdata;
    logic a_we, a_ce;
    logic [31:0] total;

    always #5 clk = ~clk;

    logic [15:0] ram [0:7];
    always_ff @(posedge clk) begin
        if (a_ce) begin
            if (a_we) ram[a_addr] <= a_wdata;
            a_rdata <= ram[a_addr];
        end
    end

    pair_sum dut (.*);

    initial begin
        int k;
        logic [31:0] exp;
        // ram = [10, 20, 30, 40, 50, 60, 70, 80]
        for (k = 0; k < 8; k++) ram[k] = 16'((k + 1) * 10);
        // sum_{i=0..5} (ram[i] + ram[i+1]) = (10+20)+(20+30)+(30+40)+(40+50)+(50+60)+(60+70) = 480
        exp = 32'd480;

        repeat (3) @(negedge clk);
        rst = 0;
        @(negedge clk);
        start = 1;
        @(negedge clk);
        start = 0;
        repeat (100) begin
            @(negedge clk);
            if (done) begin
                if (total !== exp) begin
                    $display("FAIL total=%0d expected %0d", total, exp);
                    $finish;
                end
                $display("PASS");
                $finish;
            end
        end
        $display("FAIL timeout");
        $finish;
    end
endmodule
"#,
    )
    .unwrap();

    run_iverilog(dir.path(), &sv_files, &tb);
    run_verilator_lint(&sv_files, "pair_sum");
}

#[test]
fn pipeline_for_fixed_point_fir_filter_cu_and_au() {
    let src = r#"
hls module fir_filter #(
    TAPS = 8 : TAPS > 0
) (
    signed fixed<8, 8> mem samples[TAPS],
    signed fixed<8, 8> mem coeffs[TAPS],
    signed fixed<8, 8> output out
) {
    signed fixed<8, 8> var acc = 0.0
    pipeline for (i, TAPS) {
        acc = acc + samples[i] * coeffs[i]
    }
    out = acc
}
"#;

    std::thread::scope(|s| {
        for (board, synth_cmd) in [
            (Board::Cu, "synth_ice40"),
            (Board::Au, "synth_xilinx -family xc7 -run begin:map_ffs"),
        ] {
            s.spawn(move || {
                let mut ws = Workspace::new_empty();
                ws.set_board(Some(board));
                ws.set_top(Some("fir_filter".to_owned()));
                ws.upsert_file("source/fir_filter.luc", src, FileRole::Source)
                    .unwrap();

                assert_no_errors(&mut ws);
                let translated = ws.translate();
                assert!(
                    translated.diagnostics.is_empty(),
                    "translation errors for {board:?}: {:#?}",
                    translated.diagnostics
                );

                let report = translated
                    .hls_reports
                    .iter()
                    .find(|r| matches!(r.kind, ScheduleKind::PipelineFor { .. }))
                    .expect("expected PipelineFor ScheduleReport for fir_filter");
                assert_eq!(
                    report.achieved_ii, 1,
                    "expected II=1 for fir_filter on {board:?}"
                );

                let dir = tempdir().unwrap();
                let sv_files = write_translation(dir.path(), &translated.files);
                let tb = dir.path().join("tb.sv");
                std::fs::write(
                    &tb,
                    r#"
`timescale 1ns/1ps
module tb;
    logic clk = 0;
    logic rst = 1;
    logic start = 0, done, busy;
    logic [2:0] samples_addr, coeffs_addr;
    logic signed [15:0] samples_rdata, samples_wdata, coeffs_rdata, coeffs_wdata;
    logic samples_we, samples_ce, coeffs_we, coeffs_ce;
    logic signed [15:0] out;

    always #5 clk = ~clk;

    logic signed [15:0] s_ram [0:7];
    logic signed [15:0] c_ram [0:7];
    always_ff @(posedge clk) begin
        if (samples_ce) samples_rdata <= s_ram[samples_addr];
        if (coeffs_ce) coeffs_rdata <= c_ram[coeffs_addr];
    end

    fir_filter dut (.*);

    initial begin
        // Q8.8: 1.0 = 256, 0.5 = 128, -0.5 = -128, 2.0 = 512, -2.0 = -512
        s_ram[0] =  16'sd512; c_ram[0] =  16'sd128; // +2.0 * +0.5 = +1.00 (256)
        s_ram[1] = -16'sd512; c_ram[1] =  16'sd128; // -2.0 * +0.5 = -1.00 (-256)
        s_ram[2] =  16'sd256; c_ram[2] =  16'sd256; // +1.0 * +1.0 = +1.00 (256)
        s_ram[3] =  16'sd256; c_ram[3] = -16'sd128; // +1.0 * -0.5 = -0.50 (-128)
        s_ram[4] = -16'sd256; c_ram[4] = -16'sd128; // -1.0 * -0.5 = +0.50 (+128)
        s_ram[5] =  16'sd384; c_ram[5] =  16'sd128; // +1.5 * +0.5 = +0.75 (+192)
        s_ram[6] =  16'sd0;   c_ram[6] =  16'sd256; //  0.0 * +1.0 =  0.00 (0)
        s_ram[7] =  16'sd128; c_ram[7] =  16'sd256; // +0.5 * +1.0 = +0.50 (+128)
        // Total = 1.0 - 1.0 + 1.0 - 0.5 + 0.5 + 0.75 + 0.0 + 0.5 = +2.25 = +576

        repeat (3) @(negedge clk);
        rst = 0;
        @(negedge clk);
        start = 1;
        @(negedge clk);
        start = 0;
        repeat (100) begin
            @(negedge clk);
            if (done) begin
                if (out !== 16'sd576) begin
                    $display("FAIL out=%0d expected 576", out);
                    $finish;
                end
                $display("PASS");
                $finish;
            end
        end
        $display("FAIL timeout");
        $finish;
    end
endmodule
"#,
                )
                .unwrap();

                std::thread::scope(|inner| {
                    inner.spawn(|| run_iverilog(dir.path(), &sv_files, &tb));
                    inner.spawn(|| run_verilator_lint(&sv_files, "fir_filter"));
                    inner.spawn(|| run_yosys_synth(&sv_files, "fir_filter", synth_cmd));
                });
            });
        }
    });
}

#[test]
fn timing_driven_stage_cutting_honors_family_and_target_freq_attrs() {
    let pipe_template = |attrs: &str| {
        format!(
            r#"
{attrs}
hls pipeline deep_chain (
    input a[32],
    input b[32],
    input c[32],
    input d[32],
    input e[32],
    input f[32],
    output y[32]
) {{
    y = (((((a + b) + c) + d) + e) + f)
}}
"#
        )
    };

    // 1. Cu @ 100 MHz vs Cu @ 20 MHz vs Au @ 100 MHz
    let compile_pipe = |board: Board, attrs: &str| {
        let mut ws = Workspace::new_empty();
        ws.set_board(Some(board));
        ws.set_top(Some("deep_chain".to_owned()));
        ws.upsert_file(
            "source/deep_chain.luc",
            pipe_template(attrs),
            FileRole::Source,
        )
        .unwrap();
        assert_no_errors(&mut ws);
        let tr = ws.translate();
        assert!(tr.diagnostics.is_empty(), "{:#?}", tr.diagnostics);
        tr
    };

    let cu_100 = compile_pipe(Board::Cu, "#[target_freq(\"100MHz\")]");
    let cu_20 = compile_pipe(Board::Cu, "#[target_freq(\"20MHz\")]");
    let au_100 = compile_pipe(Board::Au, "#[target_freq(\"100MHz\")]");

    let r_cu100 = &cu_100.hls_reports[0];
    let r_cu20 = &cu_20.hls_reports[0];
    let r_au100 = &au_100.hls_reports[0];

    assert!(
        r_cu100.timing_cuts > r_cu20.timing_cuts,
        "Cu @ 100MHz ({}) should insert more timing cuts than Cu @ 20MHz ({})",
        r_cu100.timing_cuts,
        r_cu20.timing_cuts
    );
    assert!(
        r_cu100.timing_cuts > r_au100.timing_cuts,
        "Cu @ 100MHz ({}) should insert more timing cuts than Au @ 100MHz ({})",
        r_cu100.timing_cuts,
        r_au100.timing_cuts
    );

    // Simulate Cu @ 100MHz deep-cut pipeline to verify exact bit-accurate behavior!
    let dir = tempdir().unwrap();
    let sv_files = write_translation(dir.path(), &cu_100.files);
    let tb = dir.path().join("tb.sv");
    std::fs::write(
        &tb,
        r#"
`timescale 1ns/1ps
module tb;
    logic clk = 0;
    logic rst = 1;
    logic in_valid = 0, out_valid;
    logic [31:0] a = 0, b = 0, c = 0, d = 0, e = 0, f = 0, y;

    always #5 clk = ~clk;

    deep_chain dut (.*);

    initial begin
        int cyc;
        repeat (3) @(negedge clk);
        rst = 0;
        @(negedge clk);
        a = 32'd10; b = 32'd20; c = 32'd30; d = 32'd40; e = 32'd50; f = 32'd60;
        in_valid = 1'b1;
        @(negedge clk);
        in_valid = 1'b0;
        for (cyc = 0; cyc < 30; cyc++) begin
            @(negedge clk);
            if (out_valid) begin
                if (y !== 32'd210) begin
                    $display("FAIL y=%0d expected 210", y);
                    $finish;
                end
                $display("PASS latency=%0d", cyc);
                $finish;
            end
        end
        $display("FAIL timeout");
        $finish;
    end
endmodule
"#,
    )
    .unwrap();
    run_iverilog(dir.path(), &sv_files, &tb);

    // 2. Standalone non-pipelined `hls module` on Cu @ 100MHz should ALSO insert
    // automatic combinational stage cuts on deep expressions!
    let mut ws_mod = Workspace::new_empty();
    ws_mod.set_board(Some(Board::Cu));
    ws_mod.set_top(Some("deep_mod".to_owned()));
    ws_mod
        .upsert_file(
            "source/deep_mod.luc",
            r#"
#[target_freq("100MHz")]
hls module deep_mod (
    input a[32],
    input b[32],
    input c[32],
    input d[32],
    output y[32]
) {
    y = ((a + b) + c) + d
}
"#,
            FileRole::Source,
        )
        .unwrap();
    assert_no_errors(&mut ws_mod);
    let tr_mod = ws_mod.translate();
    assert!(tr_mod.diagnostics.is_empty(), "{:#?}", tr_mod.diagnostics);
    assert!(
        tr_mod
            .hls_reports
            .iter()
            .any(|r| r.module_name == "deep_mod" && r.timing_cuts > 0),
        "expected automatic combinational timing cuts on Cu @ 100MHz, got: {:?}",
        tr_mod.hls_reports
    );

    let dir2 = tempdir().unwrap();
    let sv_files2 = write_translation(dir2.path(), &tr_mod.files);
    let tb2 = dir2.path().join("tb.sv");
    std::fs::write(
        &tb2,
        r#"
`timescale 1ns/1ps
module tb;
    logic clk = 0;
    logic rst = 1;
    logic start = 0, done, busy;
    logic [31:0] a = 32'd100, b = 32'd200, c = 32'd300, d = 32'd400, y;

    always #5 clk = ~clk;

    deep_mod dut (.*);

    initial begin
        repeat (3) @(negedge clk);
        rst = 0;
        @(negedge clk);
        start = 1;
        @(negedge clk);
        start = 0;
        repeat (50) begin
            @(negedge clk);
            if (done) begin
                if (y !== 32'd1000) begin
                    $display("FAIL y=%0d expected 1000", y);
                    $finish;
                end
                $display("PASS");
                $finish;
            end
        end
        $display("FAIL timeout");
        $finish;
    end
endmodule
"#,
    )
    .unwrap();
    run_iverilog(dir2.path(), &sv_files2, &tb2);
}
