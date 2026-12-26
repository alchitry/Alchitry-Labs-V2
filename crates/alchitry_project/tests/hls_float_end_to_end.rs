//! End-to-end Milestone 6 floating-point HLS verification:
//! Lucid (`float32`, `float16`, `bfloat16`, `$sqrt`, `$to_*`) ->
//! `lucid_analysis` -> `lucid_sv` -> `lucid_calyx` ->
//! `iverilog`/`vvp` bit-exact simulation + `verilator --lint-only` +
//! Yosys synthesis (`synth_ice40` for Alchitry Cu and `synth_xilinx -family xc7` for Alchitry Au).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use alchitry_boards::Board;
use alchitry_diagnostics::Severity;
use alchitry_project::{FileRole, Workspace};
use lucid_sv::{TargetFamily, TranslateOptions};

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
    let path =
        std::env::temp_dir().join(format!("alchitry_hls_fp_e2e_{}_{}", std::process::id(), id));
    std::fs::create_dir_all(&path)?;
    Ok(TempDir(path))
}

fn tool_available(name: &str) -> bool {
    Command::new(name)
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success())
        || Command::new(name)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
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
    let sim_bin = dir.join("sim.vvp");
    let mut cmd = Command::new("iverilog");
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
    let run = Command::new("vvp")
        .arg(&sim_bin)
        .output()
        .expect("spawn vvp");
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
    let mut cmd = Command::new("verilator");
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

fn run_yosys_synth(sv_files: &[PathBuf], top: &str, synth_cmd: &str) -> String {
    let mut script = String::new();
    for f in sv_files {
        script.push_str(&format!("read_verilog -sv {}; ", f.display()));
    }
    script.push_str(&format!("{synth_cmd} -top {top}; stat"));
    let out = Command::new("yosys")
        .arg("-p")
        .arg(&script)
        .output()
        .expect("spawn yosys");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "yosys ({synth_cmd}) failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    stdout
}

#[test]
fn hls_float32_float16_bfloat16_streaming_mac_pipelines_sim_lint_and_synth() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Au));
    ws.set_top(Some("top".to_owned()));
    ws.upsert_file(
        "source/fp_mac.luc",
        r#"
#[backpressure]
hls pipeline f32_mac (
    float32 stream input a,
    float32 stream input b,
    float32 stream input c,
    float32 stream output y
) {
    y = a * b + c
}

#[backpressure]
hls pipeline f16_mac (
    float16 stream input a,
    float16 stream input b,
    float16 stream input c,
    float16 stream output y
) {
    y = a * b + c
}

#[backpressure]
hls pipeline bf16_mac (
    bfloat16 stream input a,
    bfloat16 stream input b,
    bfloat16 stream input c,
    bfloat16 stream output y
) {
    y = a * b + c
}

module top (
    input clk,
    input rst,
    input in_valid,
    input out_ready,
    input a32[32],
    input b32[32],
    input c32[32],
    output y32[32],
    output v32,
    output r32,
    input a16[16],
    input b16[16],
    input c16[16],
    output y16[16],
    output v16,
    output r16,
    input abf[16],
    input bbf[16],
    input cbf[16],
    output ybf[16],
    output vbf,
    output rbf
) {
    f32_mac u32 (.clk(clk), .rst(rst))
    f16_mac u16 (.clk(clk), .rst(rst))
    bf16_mac ubf (.clk(clk), .rst(rst))

    always {
        u32.in_valid = in_valid
        u32.out_ready = out_ready
        u32.a = a32
        u32.b = b32
        u32.c = c32
        y32 = u32.y
        v32 = u32.out_valid
        r32 = u32.in_ready

        u16.in_valid = in_valid
        u16.out_ready = out_ready
        u16.a = a16
        u16.b = b16
        u16.c = c16
        y16 = u16.y
        v16 = u16.out_valid
        r16 = u16.in_ready

        ubf.in_valid = in_valid
        ubf.out_ready = out_ready
        ubf.a = abf
        ubf.b = bbf
        ubf.c = cbf
        ybf = ubf.y
        vbf = ubf.out_valid
        rbf = ubf.in_ready
    }
}
"#,
        FileRole::Source,
    )
    .unwrap();

    assert_no_errors(&mut ws);

    let translation = ws.translate_with(&TranslateOptions {
        target_family: TargetFamily::Artix7,
        ..TranslateOptions::default()
    });
    assert!(
        !translation
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error),
        "translation errors: {:#?}",
        translation.diagnostics
    );

    // Every streaming FP MAC pipeline must schedule at II = 1 with 7-cycle latency (3 mul + 3 add + 1 output stage).
    assert_eq!(translation.hls_reports.len(), 3);
    for report in &translation.hls_reports {
        assert_eq!(
            report.achieved_ii, 1,
            "expected II=1 for streaming FP MAC `{}`: {report:#?}",
            report.module_name
        );
        assert_eq!(
            report.total_latency,
            Some(7),
            "expected 7-cycle latency (3 mul + 3 add + 1 output stage) for `{}`: {report:#?}",
            report.module_name
        );
    }

    let sv_name_for = |prefix: &str| -> String {
        translation
            .hls_reports
            .iter()
            .find(|r| r.module_name.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing report for `{prefix}`"))
            .module_name
            .clone()
    };

    let dir = tempdir().unwrap();
    let sv_files = write_translation(dir.path(), &translation.files);

    if tool_available("verilator") {
        run_verilator_lint(&sv_files, "top");
    }

    if tool_available("iverilog") && tool_available("vvp") {
        // Test vectors (all exact in f32, f16, and bf16):
        // 0: 1.5 * 2.0 + 0.5   = 3.5
        // 1: -2.0 * 3.0 + 10.0 = 4.0
        // 2: 0.25 * 4.0 + (-1.0) = 0.0
        // 3: 5.0 * 1.5 + 2.5   = 10.0
        // 4: -1.5 * -2.0 + 3.0 = 6.0
        let tb = r#"module tb;
  logic clk = 0;
  always #5 clk = ~clk;
  logic rst = 1;
  logic in_valid = 0;
  logic out_ready = 1;
  logic [31:0] a32 = 0, b32 = 0, c32 = 0;
  logic [31:0] y32;
  logic v32, r32;
  logic [15:0] a16 = 0, b16 = 0, c16 = 0;
  logic [15:0] y16;
  logic v16, r16;
  logic [15:0] abf = 0, bbf = 0, cbf = 0;
  logic [15:0] ybf;
  logic vbf, rbf;

  top dut (.*);

  logic [31:0] va32[0:4];
  logic [31:0] vb32[0:4];
  logic [31:0] vc32[0:4];
  logic [31:0] ey32[0:4];

  logic [15:0] va16[0:4];
  logic [15:0] vb16[0:4];
  logic [15:0] vc16[0:4];
  logic [15:0] ey16[0:4];

  logic [15:0] vabf[0:4];
  logic [15:0] vbbf[0:4];
  logic [15:0] vcbf[0:4];
  logic [15:0] eybf[0:4];

  integer sent = 0;
  integer recvd = 0;
  integer cyc = 0;

  initial begin
    va32[0] = 32'h3fc00000; vb32[0] = 32'h40000000; vc32[0] = 32'h3f000000; ey32[0] = 32'h40600000;
    va32[1] = 32'hc0000000; vb32[1] = 32'h40400000; vc32[1] = 32'h41200000; ey32[1] = 32'h40800000;
    va32[2] = 32'h3e800000; vb32[2] = 32'h40800000; vc32[2] = 32'hbf800000; ey32[2] = 32'h00000000;
    va32[3] = 32'h40a00000; vb32[3] = 32'h3fc00000; vc32[3] = 32'h40200000; ey32[3] = 32'h41200000;
    va32[4] = 32'hbfc00000; vb32[4] = 32'hc0000000; vc32[4] = 32'h40400000; ey32[4] = 32'h40c00000;

    va16[0] = 16'h3e00; vb16[0] = 16'h4000; vc16[0] = 16'h3800; ey16[0] = 16'h4300;
    va16[1] = 16'hc000; vb16[1] = 16'h4200; vc16[1] = 16'h4900; ey16[1] = 16'h4400;
    va16[2] = 16'h3400; vb16[2] = 16'h4400; vc16[2] = 16'hbc00; ey16[2] = 16'h0000;
    va16[3] = 16'h4500; vb16[3] = 16'h3e00; vc16[3] = 16'h4100; ey16[3] = 16'h4900;
    va16[4] = 16'hbe00; vb16[4] = 16'hc000; vc16[4] = 16'h4200; ey16[4] = 16'h4600;

    vabf[0] = 16'h3fc0; vbbf[0] = 16'h4000; vcbf[0] = 16'h3f00; eybf[0] = 16'h4060;
    vabf[1] = 16'hc000; vbbf[1] = 16'h4040; vcbf[1] = 16'h4120; eybf[1] = 16'h4080;
    vabf[2] = 16'h3e80; vbbf[2] = 16'h4080; vcbf[2] = 16'hbf80; eybf[2] = 16'h0000;
    vabf[3] = 16'h40a0; vbbf[3] = 16'h3fc0; vcbf[3] = 16'h4020; eybf[3] = 16'h4120;
    vabf[4] = 16'hbfc0; vbbf[4] = 16'hc000; vcbf[4] = 16'h4040; eybf[4] = 16'h40c0;

    repeat (3) @(posedge clk);
    @(negedge clk);
    rst = 0;

    while (recvd < 5 && cyc < 80) begin
      @(negedge clk);
      // Stall downstream on cycles 7, 8, 11 to exercise the 2-entry skid buffer!
      out_ready = (cyc != 7 && cyc != 8 && cyc != 11);
      if (sent < 5) begin
        in_valid = 1;
        a32 = va32[sent]; b32 = vb32[sent]; c32 = vc32[sent];
        a16 = va16[sent]; b16 = vb16[sent]; c16 = vc16[sent];
        abf = vabf[sent]; bbf = vbbf[sent]; cbf = vcbf[sent];
      end else begin
        in_valid = 0;
      end
      @(posedge clk);
      #1;
      if (in_valid && r32) sent = sent + 1;
      if (v32 && out_ready) begin
        if (y32 !== ey32[recvd]) begin
          $display("FAIL f32[%0d] got=%h exp=%h", recvd, y32, ey32[recvd]);
          $finish;
        end
        if (y16 !== ey16[recvd]) begin
          $display("FAIL f16[%0d] got=%h exp=%h", recvd, y16, ey16[recvd]);
          $finish;
        end
        if (ybf !== eybf[recvd]) begin
          $display("FAIL bf16[%0d] got=%h exp=%h", recvd, ybf, eybf[recvd]);
          $finish;
        end
        recvd = recvd + 1;
      end
      cyc = cyc + 1;
    end
    if (recvd == 5) $display("PASS");
    else $display("FAIL timeout recvd=%0d", recvd);
    $finish;
  end
endmodule
"#;
        let tb_path = dir.path().join("tb.sv");
        std::fs::write(&tb_path, tb).unwrap();
        run_iverilog(dir.path(), &sv_files, &tb_path);
    }

    if tool_available("yosys") {
        let f32_mod = sv_name_for("f32_mac");
        let f16_mod = sv_name_for("f16_mac");
        let bf16_mod = sv_name_for("bf16_mac");
        // Synthesize bfloat16 and float16 MAC pipelines for Cu (iCE40) and all 3 for Au (Artix-7).
        let cu_bf16 = run_yosys_synth(&sv_files, &bf16_mod, "synth_ice40");
        let cu_f16 = run_yosys_synth(&sv_files, &f16_mod, "synth_ice40");
        let au_f32 = run_yosys_synth(&sv_files, &f32_mod, "synth_xilinx -family xc7");
        let au_f16 = run_yosys_synth(&sv_files, &f16_mod, "synth_xilinx -family xc7");
        let au_bf16 = run_yosys_synth(&sv_files, &bf16_mod, "synth_xilinx -family xc7");
        eprintln!(
            "=== QoR Summary ===\nCu bf16_mac:\n{}\nCu f16_mac:\n{}\nAu f32_mac:\n{}\nAu f16_mac:\n{}\nAu bf16_mac:\n{}",
            extract_stat_tail(&cu_bf16),
            extract_stat_tail(&cu_f16),
            extract_stat_tail(&au_f32),
            extract_stat_tail(&au_f16),
            extract_stat_tail(&au_bf16),
        );
    }
}

#[test]
fn hls_float32_norm_sqrt_div_and_all_casts_end_to_end() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Au));
    ws.set_top(Some("norm_and_casts".to_owned()));
    ws.upsert_file(
        "source/norm.luc",
        r#"
hls module norm_and_casts (
    float32 input x,
    float32 input y,
    signed input n[16],
    signed fixed<8, 8> input fx,
    float16 input h_in,
    bfloat16 input bf_in,
    float32 output r,
    float32 output nx,
    float16 output r_f16,
    bfloat16 output r_bf16,
    signed output r_s32[32],
    output r_u16[16],
    signed fixed<8, 8> output nx_fx88,
    float32 output cast_sum
) {
    float32 var mag_sq = x * x + y * y
    float32 var len = $sqrt(mag_sq)
    r = len
    if (len > 0.0) {
        nx = x / len
    } else {
        nx = 0.0
    }
    r_f16 = $to_float16(len)
    r_bf16 = $to_bfloat(len)
    r_s32 = $to_signed(len * 100.0)
    r_u16 = $to_int(len, 16)
    nx_fx88 = $to_fixed(nx, 8, 8)
    cast_sum = $to_float(n) + $to_float(fx) + $to_float(h_in) + $to_float(bf_in)
}
"#,
        FileRole::Source,
    )
    .unwrap();

    assert_no_errors(&mut ws);

    let translation = ws.translate_with(&TranslateOptions {
        target_family: TargetFamily::Artix7,
        ..TranslateOptions::default()
    });
    assert!(
        !translation
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error),
        "translation errors: {:#?}",
        translation.diagnostics
    );

    let dir = tempdir().unwrap();
    let sv_files = write_translation(dir.path(), &translation.files);

    if tool_available("verilator") {
        run_verilator_lint(&sv_files, "norm_and_casts");
    }

    if tool_available("iverilog") && tool_available("vvp") {
        let tb = r#"module tb;
  logic clk = 0;
  always #5 clk = ~clk;
  logic rst = 1, start = 0, done, busy;
  logic [31:0] x = 0, y = 0, r, nx, r_s32, cast_sum;
  logic [15:0] n = 0, fx = 0, h_in = 0, bf_in = 0, r_f16, r_bf16, r_u16, nx_fx88;

  norm_and_casts dut (.*);

  task automatic run_case(
    input [31:0] vx, input [31:0] vy,
    input [15:0] vn, input [15:0] vfx, input [15:0] vh, input [15:0] vbf,
    input [31:0] er, input [31:0] enx,
    input [15:0] er_f16, input [15:0] er_bf16,
    input [31:0] er_s32, input [15:0] er_u16, input [15:0] enx_fx,
    input [31:0] esum
  );
    begin
      @(negedge clk);
      x = vx; y = vy; n = vn; fx = vfx; h_in = vh; bf_in = vbf;
      start = 1;
      @(posedge clk);
      #1;
      start = 0;
      while (!done) @(posedge clk);
      #1;
      if (r !== er) begin $display("FAIL r got=%h exp=%h", r, er); $finish; end
      if (nx !== enx) begin $display("FAIL nx got=%h exp=%h", nx, enx); $finish; end
      if (r_f16 !== er_f16) begin $display("FAIL r_f16 got=%h exp=%h", r_f16, er_f16); $finish; end
      if (r_bf16 !== er_bf16) begin $display("FAIL r_bf16 got=%h exp=%h", r_bf16, er_bf16); $finish; end
      if (r_s32 !== er_s32) begin $display("FAIL r_s32 got=%h exp=%h", r_s32, er_s32); $finish; end
      if (r_u16 !== er_u16) begin $display("FAIL r_u16 got=%h exp=%h", r_u16, er_u16); $finish; end
      if (nx_fx88 !== enx_fx) begin $display("FAIL nx_fx88 got=%h exp=%h", nx_fx88, enx_fx); $finish; end
      if (cast_sum !== esum) begin $display("FAIL cast_sum got=%h exp=%h", cast_sum, esum); $finish; end
      @(posedge clk);
    end
  endtask

  initial begin
    repeat (3) @(posedge clk);
    rst = 0;
    @(posedge clk);

    // Case 1: (3.0, 4.0) -> r = 5.0, nx = 0.6 (3f19999a), nx_fx88 = trunc(0.6 * 256) = 153 (0x0099)
    // n = -10, fx = 2.5 (0x0280), h_in = 1.5 (0x3e00), bf_in = 8.0 (0x4100) -> cast_sum = 2.0 (0x40000000)
    run_case(
      32'h40400000, 32'h40800000,
      16'hfff6, 16'h0280, 16'h3e00, 16'h4100,
      32'h40a00000, 32'h3f19999a,
      16'h4500, 16'h40a0,
      32'd500, 16'd5, 16'h0099,
      32'h40000000
    );

    // Case 2: (-5.0, 12.0) -> r = 13.0, nx = -5/13 (bec4ec4f), nx_fx88 = trunc(-5/13 * 256) = -98 (0xff9e)
    // n = 4, fx = -0.5 (0xff80), h_in = 0.5 (0x3800), bf_in = -4.0 (0xc080) -> cast_sum = 0.0
    run_case(
      32'hc0a00000, 32'h41400000,
      16'd4, 16'hff80, 16'h3800, 16'hc080,
      32'h41500000, 32'hbec4ec4f,
      16'h4a80, 16'h4150,
      32'd1300, 16'd13, 16'hff9e,
      32'h00000000
    );

    // Case 3: (0.0, 0.0) -> r = 0.0, nx = 0.0
    run_case(
      32'h00000000, 32'h00000000,
      16'd0, 16'h0000, 16'h0000, 16'h0000,
      32'h00000000, 32'h00000000,
      16'h0000, 16'h0000,
      32'd0, 16'd0, 16'h0000,
      32'h00000000
    );

    $display("PASS");
    $finish;
  end
endmodule
"#;
        let tb_path = dir.path().join("tb.sv");
        std::fs::write(&tb_path, tb).unwrap();
        run_iverilog(dir.path(), &sv_files, &tb_path);
    }

    if tool_available("yosys") {
        let _au = run_yosys_synth(&sv_files, "norm_and_casts", "synth_xilinx -family xc7");
    }
}

#[test]
fn hls_float16_and_bfloat16_pipelined_dot_product_cu_and_au() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Cu));
    ws.set_top(Some("top_dots".to_owned()));
    ws.upsert_file(
        "source/fp_dot.luc",
        r#"
hls module bf16_dot (
    bfloat16 mem a[8],
    bfloat16 mem b[8],
    bfloat16 output result
) {
    bfloat16 var acc = 0.0
    pipeline for (i, 4) {
        acc = acc + a[i] * b[i]
    }
    result = acc
}

hls module f16_dot (
    float16 mem a[8],
    float16 mem b[8],
    float16 output result
) {
    float16 var acc = 0.0
    pipeline for (i, 4) {
        acc = acc + a[i] * b[i]
    }
    result = acc
}

module top_dots (
    input clk,
    input rst,
    input start,
    output bf_res[16],
    output bf_done,
    output f16_res[16],
    output f16_done,
    input bf_a_rdata[16],
    output bf_a_addr[3],
    input bf_b_rdata[16],
    output bf_b_addr[3],
    input f16_a_rdata[16],
    output f16_a_addr[3],
    input f16_b_rdata[16],
    output f16_b_addr[3]
) {
    bf16_dot u_bf (.clk(clk), .rst(rst))
    f16_dot u_f16 (.clk(clk), .rst(rst))

    always {
        u_bf.start = start
        u_bf.a_rdata = bf_a_rdata
        u_bf.b_rdata = bf_b_rdata
        bf_a_addr = u_bf.a_addr
        bf_b_addr = u_bf.b_addr
        bf_res = u_bf.result
        bf_done = u_bf.done

        u_f16.start = start
        u_f16.a_rdata = f16_a_rdata
        u_f16.b_rdata = f16_b_rdata
        f16_a_addr = u_f16.a_addr
        f16_b_addr = u_f16.b_addr
        f16_res = u_f16.result
        f16_done = u_f16.done
    }
}
"#,
        FileRole::Source,
    )
    .unwrap();

    assert_no_errors(&mut ws);

    let translation = ws.translate_with(&TranslateOptions {
        target_family: TargetFamily::Ice40,
        ..TranslateOptions::default()
    });
    assert!(
        !translation
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error),
        "translation errors: {:#?}",
        translation.diagnostics
    );

    // Both `pipeline for` dot products should modulo-schedule with II = 4 (3-cycle FP add + 1-cycle RecWrite).
    assert!(
        translation.hls_reports.len() >= 2,
        "expected schedule reports for both pipelined dot products: {:#?}",
        translation.hls_reports
    );
    for report in &translation.hls_reports {
        assert!(
            report.achieved_ii >= 4,
            "expected RecMII >= 4 for FP accumulation recurrence `{}`: {report:#?}",
            report.module_name
        );
    }

    let dir = tempdir().unwrap();
    let sv_files = write_translation(dir.path(), &translation.files);

    if tool_available("verilator") {
        run_verilator_lint(&sv_files, "top_dots");
    }

    if tool_available("iverilog") && tool_available("vvp") {
        // Dot product: [1.0, 2.0, -3.0, 0.5] . [2.0, 1.5, -1.0, 4.0]
        // = 2.0 + 3.0 + 3.0 + 2.0 = 10.0 (bf16: 16'h4120, f16: 16'h4900)
        let tb = r#"module tb;
  logic clk = 0;
  always #5 clk = ~clk;
  logic rst = 1, start = 0;
  logic [15:0] bf_res, f16_res;
  logic bf_done, f16_done;
  logic [15:0] bf_a_rdata = 0, bf_b_rdata = 0, f16_a_rdata = 0, f16_b_rdata = 0;
  logic [2:0] bf_a_addr, bf_b_addr, f16_a_addr, f16_b_addr;

  logic [15:0] bf_a_mem[0:7];
  logic [15:0] bf_b_mem[0:7];
  logic [15:0] f16_a_mem[0:7];
  logic [15:0] f16_b_mem[0:7];

  // Synchronous 1-cycle BRAM models
  always_ff @(posedge clk) begin
    bf_a_rdata  <= bf_a_mem[bf_a_addr];
    bf_b_rdata  <= bf_b_mem[bf_b_addr];
    f16_a_rdata <= f16_a_mem[f16_a_addr];
    f16_b_rdata <= f16_b_mem[f16_b_addr];
  end

  top_dots dut (.*);

  initial begin
    bf_a_mem[0] = 16'h3f80; bf_b_mem[0] = 16'h4000; // 1.0 * 2.0 = 2.0
    bf_a_mem[1] = 16'h4000; bf_b_mem[1] = 16'h3fc0; // 2.0 * 1.5 = 3.0
    bf_a_mem[2] = 16'hc040; bf_b_mem[2] = 16'hbf80; // -3.0 * -1.0 = 3.0
    bf_a_mem[3] = 16'h3f00; bf_b_mem[3] = 16'h4080; // 0.5 * 4.0 = 2.0

    f16_a_mem[0] = 16'h3c00; f16_b_mem[0] = 16'h4000; // 1.0 * 2.0 = 2.0
    f16_a_mem[1] = 16'h4000; f16_b_mem[1] = 16'h3e00; // 2.0 * 1.5 = 3.0
    f16_a_mem[2] = 16'hc200; f16_b_mem[2] = 16'hbc00; // -3.0 * -1.0 = 3.0
    f16_a_mem[3] = 16'h3800; f16_b_mem[3] = 16'h4400; // 0.5 * 4.0 = 2.0

    repeat (3) @(posedge clk);
    @(negedge clk);
    rst = 0;
    @(negedge clk);
    start = 1;
    @(posedge clk);
    #1;
    start = 0;

    begin : wait_both
      logic got_bf = 0, got_f16 = 0;
      logic [15:0] cap_bf = 0, cap_f16 = 0;
      integer cyc = 0;
      while ((!got_bf || !got_f16) && cyc < 200) begin
        @(posedge clk);
        #1;
        if (bf_done) begin got_bf = 1; cap_bf = bf_res; end
        if (f16_done) begin got_f16 = 1; cap_f16 = f16_res; end
        cyc = cyc + 1;
      end
      if (!got_bf || !got_f16) begin
        $display("FAIL timeout got_bf=%b got_f16=%b", got_bf, got_f16);
        $finish;
      end
      if (cap_bf !== 16'h4120) begin
        $display("FAIL bf16_dot got=%h exp=4120", cap_bf);
        $finish;
      end
      if (cap_f16 !== 16'h4900) begin
        $display("FAIL f16_dot got=%h exp=4900", cap_f16);
        $finish;
      end
    end

    $display("PASS");
    $finish;
  end
endmodule
"#;
        let tb_path = dir.path().join("tb.sv");
        std::fs::write(&tb_path, tb).unwrap();
        run_iverilog(dir.path(), &sv_files, &tb_path);
    }

    if tool_available("yosys") {
        let bf_mod = translation
            .hls_reports
            .iter()
            .find(|r| r.module_name.starts_with("bf16_dot"))
            .unwrap()
            .module_name
            .clone();
        let f16_mod = translation
            .hls_reports
            .iter()
            .find(|r| r.module_name.starts_with("f16_dot"))
            .unwrap()
            .module_name
            .clone();
        let cu_bf = run_yosys_synth(&sv_files, &bf_mod, "synth_ice40");
        let cu_f16 = run_yosys_synth(&sv_files, &f16_mod, "synth_ice40");
        let au_bf = run_yosys_synth(&sv_files, &bf_mod, "synth_xilinx -family xc7");
        let au_f16 = run_yosys_synth(&sv_files, &f16_mod, "synth_xilinx -family xc7");
        eprintln!(
            "=== Dot Product QoR ===\nCu bf16_dot:\n{}\nCu f16_dot:\n{}\nAu bf16_dot:\n{}\nAu f16_dot:\n{}",
            extract_stat_tail(&cu_bf),
            extract_stat_tail(&cu_f16),
            extract_stat_tail(&au_bf),
            extract_stat_tail(&au_f16),
        );
    }
}

fn extract_stat_tail(yosys_out: &str) -> String {
    yosys_out
        .lines()
        .rev()
        .take(25)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n")
}
