use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use alchitry_boards::Board;
use alchitry_diagnostics::Severity;
use alchitry_project::{FileRole, Workspace};
use alchitry_toolchain::{Profile, Tool, Toolchain};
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
    let path = std::env::temp_dir().join(format!("alchitry_hls_e2e_{}_{}", std::process::id(), id));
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

#[test]
fn hls_gcd_parametric_with_rtl_top_sim_lint_and_synth() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Cu));
    ws.set_top(Some("top".to_owned()));
    ws.upsert_file(
        "source/gcd.luc",
        r#"
hls module gcd #(
    WIDTH = 16 : WIDTH > 0
) (
    input a[WIDTH],
    input b[WIDTH],
    output result[WIDTH]
) {
    var x[WIDTH] = a
    var y[WIDTH] = b
    while (y != 0) {
        if (x > y) {
            x = x - y
        } else {
            y = y - x
        }
    }
    result = x
}
"#,
        FileRole::Source,
    )
    .unwrap();
    ws.upsert_file(
        "source/top.luc",
        r#"
module top (
    input clk,
    input rst,
    input start16,
    input a16[16],
    input b16[16],
    output done16,
    output busy16,
    output res16[16],
    input start8,
    input a8[8],
    input b8[8],
    output done8,
    output busy8,
    output res8[8]
) {
    gcd g16 (#WIDTH(16), .clk(clk), .rst(rst), .start(start16), .a(a16), .b(b16))
    gcd g8 (#WIDTH(8), .clk(clk), .rst(rst), .start(start8), .a(a8), .b(b8))

    always {
        done16 = g16.done
        busy16 = g16.busy
        res16 = g16.result
        done8 = g8.done
        busy8 = g8.busy
        res8 = g8.result
    }
}
"#,
        FileRole::Source,
    )
    .unwrap();

    assert_no_errors(&mut ws);
    assert_eq!(ws.hls_target_family(), TargetFamily::Ice40);

    let translated = ws.translate();
    assert!(
        translated.diagnostics.is_empty(),
        "translation errors: {:#?}",
        translated.diagnostics
    );

    // Check NameMap exposes both monomorphized gcd specializations and their user `var` signals.
    let gcd_maps: Vec<_> = translated
        .name_map
        .modules
        .iter()
        .filter(|m| m.lucid_module == "gcd")
        .collect();
    assert_eq!(gcd_maps.len(), 2, "expected 2 monomorphized gcd modules");
    for m in &gcd_maps {
        assert!(
            m.signals
                .iter()
                .any(|s| s.lucid_name == "x" && s.sv_name.contains("V_x")),
            "expected var `x` in NameMap for {}: {:?}",
            m.sv_module,
            m.signals
        );
        assert!(
            m.signals
                .iter()
                .any(|s| s.lucid_name == "y" && s.sv_name.contains("V_y")),
            "expected var `y` in NameMap for {}: {:?}",
            m.sv_module,
            m.signals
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
    logic start16 = 0;
    logic [15:0] a16 = 0, b16 = 0;
    logic done16, busy16;
    logic [15:0] res16;
    logic start8 = 0;
    logic [7:0] a8 = 0, b8 = 0;
    logic done8, busy8;
    logic [7:0] res8;

    always #5 clk = ~clk;

    top dut (.*);

    task automatic run16(input logic [15:0] va, input logic [15:0] vb, input logic [15:0] exp);
        int cycles;
        @(negedge clk);
        a16 = va; b16 = vb; start16 = 1;
        @(negedge clk);
        start16 = 0;
        cycles = 0;
        while (!done16 && cycles < 500) begin
            @(negedge clk);
            cycles++;
        end
        if (!done16) begin
            $display("FAIL timeout16(%0d,%0d)", va, vb);
            $finish;
        end
        if (res16 !== exp) begin
            $display("FAIL gcd16(%0d,%0d) got %0d expected %0d", va, vb, res16, exp);
            $finish;
        end
        @(negedge clk);
        if (busy16 !== 1'b0) begin
            $display("FAIL busy16 stayed high after done");
            $finish;
        end
    endtask

    task automatic run8(input logic [7:0] va, input logic [7:0] vb, input logic [7:0] exp);
        int cycles;
        @(negedge clk);
        a8 = va; b8 = vb; start8 = 1;
        @(negedge clk);
        start8 = 0;
        cycles = 0;
        while (!done8 && cycles < 500) begin
            @(negedge clk);
            cycles++;
        end
        if (!done8 || res8 !== exp) begin
            $display("FAIL gcd8(%0d,%0d) done=%0b got %0d expected %0d", va, vb, done8, res8, exp);
            $finish;
        end
    endtask

    initial begin
        repeat (3) @(negedge clk);
        rst = 0;
        run16(16'd48, 16'd18, 16'd6);
        run16(16'd1071, 16'd462, 16'd21);
        run16(16'd17, 16'd13, 16'd1);
        run16(16'd25, 16'd0, 16'd25);
        run8(8'd100, 8'd35, 8'd5);
        $display("PASS");
        $finish;
    end
endmodule
"#,
    )
    .unwrap();

    run_iverilog(dir.path(), &sv_files, &tb);
    run_verilator_lint(&sv_files, "top");
    std::thread::scope(|scope| {
        scope.spawn(|| run_yosys_synth(&sv_files, "top", "synth_ice40"));
        scope.spawn(|| run_yosys_synth(&sv_files, "top", "synth_xilinx -family xc7"));
    });
}

#[test]
fn hls_dot_product_external_and_local_mem_cu_and_au() {
    let src = r#"
hls module dot_product #(
    N = 4
) (
    mem a[N][16],
    mem b[N][16],
    output acc[32]
) {
    mem prod[N][32]
    var sum[32] = 0
    for (i, N) {
        prod[i] = a[i] * b[i]
    }
    for (i, N) {
        sum = sum + prod[i]
    }
    acc = sum
}
"#;
    let acf = r#"
STANDARD(LVCMOS33) {
    pin clk CLOCK FREQUENCY(100MHz)
}
"#;

    std::thread::scope(|scope| {
        for (board, expected_family, synth_cmd) in [
            (Board::Cu, TargetFamily::Ice40, "synth_ice40"),
            (
                Board::Au,
                TargetFamily::Artix7,
                "synth_xilinx -family xc7 -run begin:map_ffs",
            ),
        ] {
            scope.spawn(move || {
                let mut ws = Workspace::new_empty();
                ws.set_board(Some(board));
                ws.set_top(Some("dot_product".to_owned()));
                ws.upsert_file("source/dot_product.luc", src, FileRole::Source)
                    .unwrap();
                ws.upsert_file("constraint/clock.acf", acf, FileRole::Source)
                    .unwrap();

                // Analyze so constraint cache is populated.
                let _ = ws.diagnostics();
                assert_eq!(ws.hls_target_family(), expected_family);
                assert!(
                    ws.hls_clock_period_ns()
                        .is_some_and(|ns| (ns - 10.0).abs() < 1e-6),
                    "expected 10ns clock period from 100MHz .acf, got {:?}",
                    ws.hls_clock_period_ns()
                );

                let translated = ws.translate();
                assert!(
                    translated.diagnostics.is_empty(),
                    "translation errors for {board:?}: {:#?}",
                    translated.diagnostics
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
    logic start = 0;
    logic done, busy;
    logic [1:0] a_addr, b_addr;
    logic [15:0] a_rdata, b_rdata, a_wdata, b_wdata;
    logic a_we, a_ce, b_we, b_ce;
    logic [31:0] acc;

    always #5 clk = ~clk;

    logic [15:0] mem_a [0:3];
    logic [15:0] mem_b [0:3];

    always_ff @(posedge clk) begin
        if (a_ce) begin
            if (a_we) mem_a[a_addr] <= a_wdata;
            a_rdata <= mem_a[a_addr];
        end
        if (b_ce) begin
            if (b_we) mem_b[b_addr] <= b_wdata;
            b_rdata <= mem_b[b_addr];
        end
    end

    dot_product dut (.*);

    initial begin
        mem_a[0] = 16'd3;  mem_b[0] = 16'd2;
        mem_a[1] = 16'd5;  mem_b[1] = 16'd4;
        mem_a[2] = 16'd7;  mem_b[2] = 16'd6;
        mem_a[3] = 16'd11; mem_b[3] = 16'd8;
        repeat (3) @(negedge clk);
        rst = 0;
        @(negedge clk);
        start = 1;
        @(negedge clk);
        start = 0;
        repeat (1000) begin
            @(negedge clk);
            if (done) begin
                // 3*2 + 5*4 + 7*6 + 11*8 = 6 + 20 + 42 + 88 = 156
                if (acc !== 32'd156) begin
                    $display("FAIL got %0d expected 156", acc);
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
                run_verilator_lint(&sv_files, "dot_product");
                run_yosys_synth(&sv_files, "dot_product", synth_cmd);
            });
        }
    });
}

#[test]
fn hls_signed_fixed_point_arithmetic() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Au));
    ws.upsert_file(
        "source/fx_lerp.luc",
        r#"
hls module fx_lerp (
    signed fixed<8, 8> input a,
    signed fixed<8, 8> input b,
    signed fixed<8, 8> input t,
    signed fixed<8, 8> output y
) {
    const OFFSET = $fixed_point(0.25, 16, 8)
    signed fixed<8, 8> var bias = 0.25
    signed fixed<8, 8> var diff = b - a
    signed fixed<8, 8> var scaled = diff * t
    y = a + scaled + OFFSET + bias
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
    logic start = 0;
    logic done, busy;
    logic signed [15:0] a, b, t, y;

    always #5 clk = ~clk;

    fx_lerp dut (.*);

    task automatic run_case(
        input logic signed [15:0] va,
        input logic signed [15:0] vb,
        input logic signed [15:0] vt,
        input logic signed [15:0] exp
    );
        int cycles;
        @(negedge clk);
        a = va; b = vb; t = vt; start = 1;
        @(negedge clk);
        start = 0;
        cycles = 0;
        while (!done && cycles < 200) begin
            @(negedge clk);
            cycles++;
        end
        if (!done || y !== exp) begin
            $display("FAIL a=%0d b=%0d t=%0d got=%0d exp=%0d", va, vb, vt, y, exp);
            $finish;
        end
    endtask

    initial begin
        repeat (3) @(negedge clk);
        rst = 0;
        // a=1.5 (384), b=3.5 (896), t=0.5 (128) => 1.5 + 1.0 + 0.25 + 0.25 = 3.0 (768)
        run_case(16'sd384, 16'sd896, 16'sd128, 16'sd768);
        // a=-2.0 (-512), b=6.0 (1536), t=0.25 (64) => -2.0 + 2.0 + 0.25 + 0.25 = 0.5 (128)
        run_case(-16'sd512, 16'sd1536, 16'sd64, 16'sd128);
        // a=0.0 (0), b=-4.0 (-1024), t=0.5 (128) => -2.0 + 0.25 + 0.25 = -1.5 (-384)
        run_case(16'sd0, -16'sd1024, 16'sd128, -16'sd384);
        $display("PASS");
        $finish;
    end
endmodule
"#,
    )
    .unwrap();

    run_iverilog(dir.path(), &sv_files, &tb);
}

#[test]
fn hls_struct_case_repeat_subcall_and_share_false() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Au));
    ws.set_top(Some("point_op".to_owned()));
    ws.upsert_file(
        "source/sq.luc",
        r#"
#[share(false)]
hls module sq #(
    W = 8
) (
    input v[W],
    output out[16]
) {
    out = v * v
}
"#,
        FileRole::Source,
    )
    .unwrap();
    ws.upsert_file(
        "source/point_op.luc",
        r#"
global Types {
    struct point {
        x[8],
        y[8]
    }
}

hls module point_op (
    input p<Types.point>,
    input mode[2],
    output res[16]
) {
    sq s1 (#W(8))
    sq s2 (#W(8))
    var acc[16] = 0
    case (mode) {
        2d0:
            var sx[16] = 0
            var sy[16] = 0
            par {
                sx = s1(p.x)
                sy = s2(p.y)
            }
            acc = sx + sy
        2d1:
            var rev[8] = 0
            repeat (i, 8) {
                rev[i] = p.x[7 - i]
            }
            acc = c{8d0, rev}
        default:
            var q<Types.point> = <Types.point>(.x(p.y), .y(p.x))
            acc = $flatten(q)
    }
    res = acc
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
    logic start = 0;
    logic done, busy;
    logic [15:0] p;
    logic [1:0] mode;
    logic [15:0] res;

    always #5 clk = ~clk;

    point_op dut (.*);

    task automatic run_case(input logic [7:0] px, input logic [7:0] py, input logic [1:0] m, input logic [15:0] exp);
        int cycles;
        @(negedge clk);
        p = {px, py}; mode = m; start = 1;
        @(negedge clk);
        start = 0;
        cycles = 0;
        while (!done && cycles < 200) begin
            @(negedge clk);
            cycles++;
        end
        if (!done || res !== exp) begin
            $display("FAIL px=%0h py=%0h mode=%0d got=%0h exp=%0h", px, py, m, res, exp);
            $finish;
        end
    endtask

    initial begin
        repeat (3) @(negedge clk);
        rst = 0;
        // mode 0: 3^2 + 4^2 = 25
        run_case(8'd3, 8'd4, 2'd0, 16'd25);
        // mode 1: bit-reverse 8'b1011_0001 = 8'b1000_1101 = 8'h8D
        run_case(8'b1011_0001, 8'h00, 2'd1, 16'h008D);
        // default: swap fields {py, px}
        run_case(8'h12, 8'hAB, 2'd2, 16'hAB12);
        $display("PASS");
        $finish;
    end
endmodule
"#,
    )
    .unwrap();

    run_iverilog(dir.path(), &sv_files, &tb);
}

#[test]
fn hls_pipeline_with_and_without_backpressure() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Au));
    ws.upsert_file(
        "source/pipes.luc",
        r#"
hls pipeline mul_add (
    input a[16],
    input b[16],
    input c[16],
    output y[32]
) {
    y = a * b + c
}

#[backpressure]
hls pipeline bp_mul_add (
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
    always #5 clk = ~clk;

    logic in_valid1 = 0, out_valid1;
    logic [15:0] a1 = 0, b1 = 0, c1 = 0;
    logic [31:0] y1;
    mul_add u1 (
        .clk(clk), .rst(rst),
        .in_valid(in_valid1), .out_valid(out_valid1),
        .a(a1), .b(b1), .c(c1), .y(y1)
    );

    logic in_valid2 = 0, in_ready2, out_valid2, out_ready2 = 0;
    logic [15:0] a2 = 0, b2 = 0, c2 = 0;
    logic [31:0] y2;
    bp_mul_add u2 (
        .clk(clk), .rst(rst),
        .in_valid(in_valid2), .in_ready(in_ready2),
        .out_valid(out_valid2), .out_ready(out_ready2),
        .a(a2), .b(b2), .c(c2), .y(y2)
    );

    initial begin
        int cycles;
        repeat (3) @(negedge clk);
        rst = 0;

        // 1. Free-running pipeline: 7 * 9 + 5 = 68
        @(negedge clk);
        a1 = 16'd7; b1 = 16'd9; c1 = 16'd5; in_valid1 = 1;
        @(negedge clk);
        in_valid1 = 0;
        cycles = 0;
        while (!out_valid1 && cycles < 100) begin
            @(negedge clk);
            cycles++;
        end
        if (!out_valid1 || y1 !== 32'd68) begin
            $display("FAIL mul_add out_valid=%0b y1=%0d expected 68", out_valid1, y1);
            $finish;
        end

        // 2. Backpressured pipeline with out_ready=0: 12 * 10 + 3 = 123
        @(negedge clk);
        if (!in_ready2) begin
            $display("FAIL bp_mul_add expected in_ready=1 when idle");
            $finish;
        end
        a2 = 16'd12; b2 = 16'd10; c2 = 16'd3; in_valid2 = 1; out_ready2 = 0;
        @(negedge clk);
        in_valid2 = 0;
        cycles = 0;
        while (!out_valid2 && cycles < 100) begin
            @(negedge clk);
            cycles++;
        end
        if (!out_valid2 || y2 !== 32'd123) begin
            $display("FAIL bp_mul_add first result out_valid=%0b y2=%0d expected 123", out_valid2, y2);
            $finish;
        end
        // Hold out_ready=0 for 5 cycles: out_valid and y2 must remain held!
        repeat (5) begin
            @(negedge clk);
            if (!out_valid2 || y2 !== 32'd123) begin
                $display("FAIL backpressure stall broken: out_valid=%0b y2=%0d", out_valid2, y2);
                $finish;
            end
        end
        // Release backpressure: accept output and immediately issue next transaction
        out_ready2 = 1;
        @(negedge clk);
        if (out_valid2 !== 1'b0 || in_ready2 !== 1'b1) begin
            $display("FAIL backpressure release: out_valid=%0b in_ready=%0b", out_valid2, in_ready2);
            $finish;
        end
        // Second transaction: 4 * 5 + 1 = 21
        a2 = 16'd4; b2 = 16'd5; c2 = 16'd1; in_valid2 = 1;
        @(negedge clk);
        in_valid2 = 0;
        cycles = 0;
        while (!out_valid2 && cycles < 100) begin
            @(negedge clk);
            cycles++;
        end
        if (!out_valid2 || y2 !== 32'd21) begin
            $display("FAIL bp_mul_add second result y2=%0d expected 21", y2);
            $finish;
        end

        $display("PASS");
        $finish;
    end
endmodule
"#,
    )
    .unwrap();

    run_iverilog(dir.path(), &sv_files, &tb);
    run_verilator_lint(&sv_files, "bp_mul_add");
}

#[test]
fn hls_sv_interop_unmodified_sv_calls_parameterized_hls() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Cu));
    ws.upsert_file(
        "source/hls_gcd.luc",
        r#"
hls module hls_gcd #(
    WIDTH = 16 : WIDTH > 0
) (
    input a[WIDTH],
    input b[WIDTH],
    output result[WIDTH]
) {
    var x[WIDTH] = a
    var y[WIDTH] = b
    while (y != 0) {
        if (x > y) {
            x = x - y
        } else {
            y = y - x
        }
    }
    result = x
}
"#,
        FileRole::Source,
    )
    .unwrap();

    let sv_tb = r#"
`timescale 1ns/1ps
module sv_hls_tb;
    logic clk = 0;
    logic rst = 1;
    always #5 clk = ~clk;

    logic start12 = 0, done12, busy12;
    logic [11:0] a12 = 12'd144, b12 = 12'd60, res12;
    hls_gcd #(.WIDTH(12)) u12 (
        .clk(clk), .rst(rst), .start(start12), .done(done12), .busy(busy12),
        .a(a12), .b(b12), .result(res12)
    );

    logic start8 = 0, done8, busy8;
    logic [7:0] a8 = 8'd84, b8 = 8'd36, res8;
    hls_gcd #(.WIDTH(8)) u8 (
        .clk(clk), .rst(rst), .start(start8), .done(done8), .busy(busy8),
        .a(a8), .b(b8), .result(res8)
    );

    initial begin
        int cycles;
        repeat (3) @(negedge clk);
        rst = 0;
        @(negedge clk);
        start12 = 1; start8 = 1;
        @(negedge clk);
        start12 = 0; start8 = 0;
        cycles = 0;
        while ((!done12 || !done8) && cycles < 200) begin
            @(negedge clk);
            cycles++;
            if (done12 && res12 !== 12'd12) begin
                $display("FAIL u12 got %0d expected 12", res12);
                $finish;
            end
            if (done8 && res8 !== 8'd12) begin
                $display("FAIL u8 got %0d expected 12", res8);
                $finish;
            end
        end
        if (res12 !== 12'd12 || res8 !== 8'd12) begin
            $display("FAIL final res12=%0d res8=%0d", res12, res8);
            $finish;
        end
        $display("PASS");
        $finish;
    end
endmodule
"#;

    assert_no_errors(&mut ws);
    let translated = ws.translate_with_extra_sv(
        &TranslateOptions {
            simulation: true,
            ..Default::default()
        },
        &[(PathBuf::from("test/sv_hls_tb.sv"), sv_tb.to_owned())],
    );
    assert!(
        translated.diagnostics.is_empty(),
        "translation errors: {:#?}",
        translated.diagnostics
    );

    // Must emit dispatch wrapper `hls_gcd.sv` plus both specialized implementations.
    let names: Vec<&str> = translated.files.iter().map(|f| f.name.as_str()).collect();
    assert!(
        names.contains(&"hls_gcd.sv"),
        "expected SV dispatch wrapper hls_gcd.sv, got {names:?}"
    );
    assert!(
        names.iter().any(|n| n.starts_with("hls_gcd__WIDTH_12")),
        "expected WIDTH=12 specialization, got {names:?}"
    );
    assert!(
        names.iter().any(|n| n.starts_with("hls_gcd__WIDTH_8")),
        "expected WIDTH=8 specialization, got {names:?}"
    );

    let dir = tempdir().unwrap();
    let sv_files = write_translation(dir.path(), &translated.files);
    let tb_path = dir.path().join("sv_hls_tb.sv");
    std::fs::write(&tb_path, sv_tb).unwrap();

    run_iverilog(dir.path(), &sv_files, &tb_path);
}
