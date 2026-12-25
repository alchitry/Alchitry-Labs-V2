use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use alchitry_diagnostics::{FileId, Severity};
use lucid_calyx::{CompileOptions, CompiledHls, TargetFamily, compile_calyx_source, spike};
use sv_adapter::{SvOptions, SvSource, analyze};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

fn temp_work_dir(label: &str) -> PathBuf {
    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "lucid_calyx_test_{}_{}_{}",
        std::process::id(),
        id,
        label
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp work dir");
    dir
}

fn tool_available(tool: &str) -> bool {
    Command::new(tool)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
        || Command::new(tool)
            .arg("-V")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
}

fn assert_sv_adapter_clean(compiled: &CompiledHls, expected_top: &str, expected_ports: &[&str]) {
    let mut sources = vec![SvSource {
        file: FileId(0),
        path: PathBuf::from("alchitry_hls_primitives.sv"),
        text: compiled.primitives_sv.clone(),
    }];
    for (idx, module) in compiled.modules.iter().enumerate() {
        sources.push(SvSource {
            file: FileId((idx + 1) as u32),
            path: PathBuf::from(format!("{}.sv", module.name)),
            text: module.sv.clone(),
        });
    }
    let analysis = analyze(&sources, &[], &SvOptions::default());
    let errors: Vec<_> = analysis
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(
        errors.is_empty(),
        "sv_adapter reported errors on `{expected_top}`: {errors:#?}\n--- primitives ---\n{}\n--- module ---\n{}",
        compiled.primitives_sv,
        compiled
            .modules
            .iter()
            .map(|m| m.sv.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    );
    let top = analysis
        .modules
        .iter()
        .find(|m| m.name == expected_top)
        .unwrap_or_else(|| panic!("expected sv_adapter module `{expected_top}`"));
    let port_names: Vec<&str> = top.ports.iter().map(|p| p.name.as_str()).collect();
    assert!(
        !port_names.contains(&"go"),
        "expected Calyx internal `go` port to be emitted as `start` on `{expected_top}`, found {port_names:?}"
    );
    assert!(
        !port_names.contains(&"reset"),
        "expected Calyx internal `reset` port to be emitted as `rst` on `{expected_top}`, found {port_names:?}"
    );
    for expected in expected_ports {
        assert!(
            port_names.contains(expected),
            "expected port `{expected}` on `{expected_top}`, found {port_names:?}"
        );
    }
}

fn run_iverilog_tb(label: &str, compiled: &CompiledHls, tb_sv: &str) {
    if !tool_available("iverilog") || !tool_available("vvp") {
        eprintln!("skipping iverilog test `{label}`: iverilog/vvp not on PATH");
        return;
    }
    let dir = temp_work_dir(label);
    let dut_path = dir.join("dut.sv");
    let tb_path = dir.join("tb.sv");
    let sim_path = dir.join("sim.vvp");
    fs::write(&dut_path, compiled.combined_sv()).expect("write dut.sv");
    fs::write(&tb_path, tb_sv).expect("write tb.sv");

    let compile = Command::new("iverilog")
        .args(["-g2012", "-Wall", "-o"])
        .arg(&sim_path)
        .arg(&dut_path)
        .arg(&tb_path)
        .output()
        .expect("invoke iverilog");
    assert!(
        compile.status.success(),
        "iverilog failed for `{label}`:\nstdout:\n{}\nstderr:\n{}\n--- dut.sv ---\n{}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr),
        compiled.combined_sv()
    );

    let run = Command::new("vvp")
        .arg(&sim_path)
        .output()
        .expect("invoke vvp");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && stdout.contains("PASS") && !stdout.contains("FAIL"),
        "simulation failed for `{label}`:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn spike_kernels_compile_and_parse_with_sv_adapter() {
    for target in [TargetFamily::Ice40, TargetFamily::Artix7] {
        let opts = CompileOptions::for_target(target);

        let gcd = spike::compile_gcd(&opts).expect("compile gcd");
        assert_sv_adapter_clean(
            &gcd,
            "gcd",
            &[
                "clk", "rst", "start", "done", "busy", "a_in", "b_in", "result",
            ],
        );
        // Calyx's cell-share pass should collapse the two mutually exclusive
        // subtractors (`sub_a` and `sub_b`) into a single shared `std_sub`.
        let sub_instances = gcd.modules[0].sv.matches("  std_sub #(").count();
        assert!(
            sub_instances <= 1,
            "expected shared std_sub in gcd ({target:?}), found {sub_instances}"
        );

        let dot = spike::compile_dot_product(&opts).expect("compile dot_product");
        assert_sv_adapter_clean(
            &dot,
            "dot_product",
            &[
                "clk",
                "rst",
                "start",
                "done",
                "busy",
                "load_en",
                "load_addr",
                "load_a",
                "load_b",
                "len",
                "result",
            ],
        );
        assert!(dot.primitives_sv.contains("module seq_mem_d1"));
        assert!(dot.primitives_sv.contains("module std_mult_pipe"));
        // Unused primitives must not be emitted.
        assert!(!dot.primitives_sv.contains("module std_div_pipe"));

        let fmac = spike::compile_fixed_mac(&opts).expect("compile fixed_mac");
        assert_sv_adapter_clean(
            &fmac,
            "fixed_mac",
            &[
                "clk", "rst", "start", "done", "busy", "x0", "c0", "x1", "c1", "y",
            ],
        );
        assert!(fmac.primitives_sv.contains("module std_fp_smult_pipe"));
        assert!(fmac.primitives_sv.contains("module std_fp_sadd"));
        assert_eq!(
            fmac.modules[0].sv.matches("  std_fp_smult_pipe #(").count(),
            1,
            "fixed_mac should reuse a single signed fixed-point multiplier"
        );
    }
}

#[test]
fn multi_component_calyx_deduplicates_primitives() {
    let source = r#"
component add_one(x: 8) -> (y: 8) {
  cells {
    r = std_reg(8);
    a = std_add(8);
  }
  wires {
    group run {
      a.left = x;
      a.right = 8'd1;
      r.in = a.out;
      r.write_en = 1'd1;
      run[done] = r.done;
    }
    y = r.out;
  }
  control { run; }
}

component main(x: 8) -> (y: 8) {
  cells {
    helper = add_one();
    out_r = std_reg(8);
  }
  wires {
    group save {
      out_r.in = helper.y;
      out_r.write_en = 1'd1;
      save[done] = out_r.done;
    }
    y = out_r.out;
  }
  control {
    seq {
      invoke helper(x = x)();
      save;
    }
  }
}
"#;
    let compiled = compile_calyx_source(source, &CompileOptions::for_target(TargetFamily::Ice40))
        .expect("compile multi-component calyx");
    assert_eq!(compiled.modules.len(), 2);
    assert_eq!(
        compiled.primitives_sv.matches("module std_reg").count(),
        1,
        "std_reg must only be emitted once across multiple components"
    );
    assert_sv_adapter_clean(
        &compiled,
        "main",
        &["clk", "rst", "start", "done", "busy", "x", "y"],
    );
    assert_sv_adapter_clean(
        &compiled,
        "add_one",
        &["clk", "rst", "start", "done", "busy", "x", "y"],
    );

    let tb = r#"
`timescale 1ns/1ps
module tb;
  logic clk = 0;
  logic rst = 1;
  logic start = 0;
  logic done;
  logic busy;
  logic [7:0] x, y;

  always #5 clk = ~clk;

  main dut (.clk(clk), .rst(rst), .start(start), .done(done), .busy(busy), .x(x), .y(y));

  initial begin
    repeat (3) @(negedge clk);
    rst = 0;
    @(negedge clk);
    if (busy !== 1'b0) begin
      $display("FAIL expected idle busy=0 before start");
      $finish;
    end
    // 1-cycle start pulse
    x = 8'd41;
    start = 1;
    @(negedge clk);
    start = 0;
    begin
      int cycles;
      cycles = 0;
      while (!done && cycles < 500) begin
        @(negedge clk);
        cycles++;
      end
      if (!done) begin
        $display("FAIL timeout on first multi-component pulse");
        $finish;
      end
    end
    if (y !== 8'd42) begin
      $display("FAIL expected 42, got %0d", y);
      $finish;
    end
    @(negedge clk);
    if (busy !== 1'b0) begin
      $display("FAIL expected busy=0 after completion");
      $finish;
    end
    // Back-to-back second 1-cycle pulse to verify child component resets cleanly
    x = 8'd99;
    start = 1;
    @(negedge clk);
    start = 0;
    begin
      int cycles;
      cycles = 0;
      while (!done && cycles < 500) begin
        @(negedge clk);
        cycles++;
      end
      if (!done) begin
        $display("FAIL timeout on second multi-component pulse");
        $finish;
      end
    end
    if (y !== 8'd100) begin
      $display("FAIL expected 100, got %0d", y);
      $finish;
    end
    $display("PASS");
    $finish;
  end
endmodule
"#;
    run_iverilog_tb("multi_component_start", &compiled, tb);
}

#[test]
fn simulate_gcd_end_to_end() {
    let tb = r#"
`timescale 1ns/1ps
module tb;
  logic clk = 0;
  logic rst = 1;
  logic start = 0;
  logic done;
  logic busy;
  logic [15:0] a_in, b_in, result;

  always #5 clk = ~clk;

  gcd dut (
    .clk(clk),
    .rst(rst),
    .start(start),
    .done(done),
    .busy(busy),
    .a_in(a_in),
    .b_in(b_in),
    .result(result)
  );

  // 1-cycle start pulse (Lucid idiomatic usage)
  task automatic run_pulse(input [15:0] a, input [15:0] b, input [15:0] expected);
    int cycles;
    bit saw_busy;
    begin
      if (busy !== 1'b0) begin
        $display("FAIL gcd busy=1 before start");
        $finish;
      end
      a_in = a;
      b_in = b;
      start = 1;
      cycles = 0;
      saw_busy = 0;
      @(negedge clk);
      start = 0;
      while (!done && cycles < 5000) begin
        if (busy) saw_busy = 1;
        @(negedge clk);
        cycles++;
      end
      if (!done) begin
        $display("FAIL timeout on gcd(%0d, %0d)", a, b);
        $finish;
      end
      if (!saw_busy) begin
        $display("FAIL busy never asserted during gcd(%0d, %0d)", a, b);
        $finish;
      end
      if (result !== expected) begin
        $display("FAIL gcd(%0d, %0d) = %0d, expected %0d", a, b, result, expected);
        $finish;
      end
      @(negedge clk);
      if (busy !== 1'b0) begin
        $display("FAIL gcd busy remained high after done");
        $finish;
      end
    end
  endtask

  // Level-held start until done (also supported)
  task automatic run_level(input [15:0] a, input [15:0] b, input [15:0] expected);
    int cycles;
    begin
      a_in = a;
      b_in = b;
      start = 1;
      cycles = 0;
      @(negedge clk);
      while (!done && cycles < 5000) begin
        @(negedge clk);
        cycles++;
      end
      if (!done) begin
        $display("FAIL timeout on level gcd(%0d, %0d)", a, b);
        $finish;
      end
      if (result !== expected) begin
        $display("FAIL level gcd(%0d, %0d) = %0d, expected %0d", a, b, result, expected);
        $finish;
      end
      start = 0;
      @(negedge clk);
    end
  endtask

  initial begin
    repeat (3) @(negedge clk);
    rst = 0;
    @(negedge clk);
    run_pulse(16'd48, 16'd18, 16'd6);
    run_pulse(16'd1071, 16'd462, 16'd21);
    run_pulse(16'd17, 16'd13, 16'd1);
    run_pulse(16'd100, 16'd100, 16'd100);
    run_level(16'd65535, 16'd255, 16'd255);
    $display("PASS");
    $finish;
  end
endmodule
"#;
    for target in [TargetFamily::Ice40, TargetFamily::Artix7] {
        let compiled =
            spike::compile_gcd(&CompileOptions::for_target(target)).expect("compile gcd");
        run_iverilog_tb(&format!("gcd_{target:?}"), &compiled, tb);
    }
}

#[test]
fn simulate_dot_product_ice40_and_artix7() {
    let tb = r#"
`timescale 1ns/1ps
module tb;
  logic clk = 0;
  logic rst = 1;
  logic start = 0;
  logic done;
  logic busy;
  logic load_en = 0;
  logic [5:0] load_addr = 0;
  logic [15:0] load_a = 0;
  logic [15:0] load_b = 0;
  logic [6:0] len = 0;
  logic [31:0] result;

  always #5 clk = ~clk;

  dot_product dut (
    .clk(clk),
    .rst(rst),
    .start(start),
    .done(done),
    .busy(busy),
    .load_en(load_en),
    .load_addr(load_addr),
    .load_a(load_a),
    .load_b(load_b),
    .len(len),
    .result(result)
  );

  task automatic run_start_pulse();
    int cycles;
    begin
      start = 1;
      cycles = 0;
      @(negedge clk);
      start = 0;
      while (!done && cycles < 5000) begin
        @(negedge clk);
        cycles++;
      end
      if (!done) begin
        $display("FAIL timeout");
        $finish;
      end
      @(negedge clk);
    end
  endtask

  task automatic load_pair(input [5:0] idx, input [15:0] a, input [15:0] b);
    begin
      load_en = 1;
      load_addr = idx;
      load_a = a;
      load_b = b;
      run_start_pulse();
      load_en = 0;
    end
  endtask

  initial begin
    repeat (3) @(negedge clk);
    rst = 0;
    @(negedge clk);

    // a = [3, 5, 7, 11, 13, 17, 19, 23]
    // b = [2, 4, 6,  8, 10, 12, 14, 16]
    // dot(8) = 6 + 20 + 42 + 88 + 130 + 204 + 266 + 368 = 1124
    // dot(4) = 6 + 20 + 42 + 88 = 156
    load_pair(6'd0, 16'd3,  16'd2);
    load_pair(6'd1, 16'd5,  16'd4);
    load_pair(6'd2, 16'd7,  16'd6);
    load_pair(6'd3, 16'd11, 16'd8);
    load_pair(6'd4, 16'd13, 16'd10);
    load_pair(6'd5, 16'd17, 16'd12);
    load_pair(6'd6, 16'd19, 16'd14);
    load_pair(6'd7, 16'd23, 16'd16);

    load_en = 0;
    len = 7'd8;
    run_start_pulse();
    if (result !== 32'd1124) begin
      $display("FAIL dot(8) = %0d, expected 1124", result);
      $finish;
    end

    len = 7'd4;
    run_start_pulse();
    if (result !== 32'd156) begin
      $display("FAIL dot(4) = %0d, expected 156", result);
      $finish;
    end

    $display("PASS");
    $finish;
  end
endmodule
"#;
    for target in [TargetFamily::Ice40, TargetFamily::Artix7] {
        let compiled =
            spike::compile_dot_product(&CompileOptions::for_target(target)).expect("compile dot");
        run_iverilog_tb(&format!("dot_product_{target:?}"), &compiled, tb);
    }
}

#[test]
fn simulate_signed_q8_8_fixed_mac_ice40_and_artix7() {
    let tb = r#"
`timescale 1ns/1ps
module tb;
  logic clk = 0;
  logic rst = 1;
  logic start = 0;
  logic done;
  logic busy;
  logic [15:0] x0, c0, x1, c1, y;

  always #5 clk = ~clk;

  fixed_mac dut (
    .clk(clk),
    .rst(rst),
    .start(start),
    .done(done),
    .busy(busy),
    .x0(x0),
    .c0(c0),
    .x1(x1),
    .c1(c1),
    .y(y)
  );

  task automatic run_case(
    input signed [15:0] ix0,
    input signed [15:0] ic0,
    input signed [15:0] ix1,
    input signed [15:0] ic1,
    input signed [15:0] expected
  );
    int cycles;
    begin
      x0 = ix0;
      c0 = ic0;
      x1 = ix1;
      c1 = ic1;
      start = 1;
      cycles = 0;
      @(negedge clk);
      start = 0;
      while (!done && cycles < 5000) begin
        @(negedge clk);
        cycles++;
      end
      if (!done) begin
        $display("FAIL timeout on fixed_mac");
        $finish;
      end
      if ($signed(y) !== expected) begin
        $display("FAIL fixed_mac got 0x%04h (%0d), expected 0x%04h (%0d)", y, $signed(y), expected, expected);
        $finish;
      end
      @(negedge clk);
    end
  endtask

  initial begin
    repeat (3) @(negedge clk);
    rst = 0;
    @(negedge clk);
    // Q8.8: 1.0 == 16'sh0100 (256)
    // Case 1: 1.5 * 2.25 + (-0.5) * 4.0 = 3.375 - 2.0 = 1.375 (0x0160)
    run_case(16'sh0180, 16'sh0240, -16'sh0080, 16'sh0400, 16'sh0160);
    // Case 2: (-3.25) * (-1.5) + 0.75 * (-2.5) = 4.875 - 1.875 = 3.0 (0x0300)
    run_case(-16'sh0340, -16'sh0180, 16'sh00C0, -16'sh0280, 16'sh0300);
    // Case 3: INT_MIN (-128.0 = 0x8000) * 0.5 + 1.0 * 0.5 = -63.5 (-0x3F80 = 0xC080)
    run_case(-16'sh8000, 16'sh0080, 16'sh0100, 16'sh0080, -16'sh3F80);
    $display("PASS");
    $finish;
  end
endmodule
"#;
    for target in [TargetFamily::Ice40, TargetFamily::Artix7] {
        let compiled = spike::compile_fixed_mac(&CompileOptions::for_target(target))
            .expect("compile fixed_mac");
        run_iverilog_tb(&format!("fixed_mac_{target:?}"), &compiled, tb);
    }
}

#[test]
fn verilator_lints_emitted_verilog() {
    if !tool_available("verilator") {
        eprintln!("skipping verilator lint test: verilator not on PATH");
        return;
    }
    let dir = temp_work_dir("verilator_lint");
    for target in [TargetFamily::Ice40, TargetFamily::Artix7] {
        let opts = CompileOptions::for_target(target);
        for (name, compiled) in [
            ("gcd", spike::compile_gcd(&opts).unwrap()),
            ("dot_product", spike::compile_dot_product(&opts).unwrap()),
            ("fixed_mac", spike::compile_fixed_mac(&opts).unwrap()),
        ] {
            let sv_path = dir.join(format!("{name}_{target:?}.sv"));
            fs::write(&sv_path, compiled.combined_sv()).unwrap();
            let output = Command::new("verilator")
                .args([
                    "--lint-only",
                    "-Wno-WIDTHEXPAND",
                    "-Wno-WIDTHTRUNC",
                    "--top-module",
                    name,
                ])
                .arg(&sv_path)
                .output()
                .expect("run verilator");
            assert!(
                output.status.success(),
                "verilator lint failed for `{name}` ({target:?}):\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

fn run_yosys(dir: &Path, script: &str) -> String {
    let output = Command::new("yosys")
        .current_dir(dir)
        .args(["-p", script])
        .output()
        .expect("invoke yosys");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "yosys failed:\nscript: {script}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    stdout
}

#[test]
fn synthesize_and_pnr_cu_ice40_and_synth_au_artix7() {
    if !tool_available("yosys") {
        eprintln!("skipping synthesis benchmark: yosys not on PATH");
        return;
    }
    let dir = temp_work_dir("fpga_synth");

    // --- 1. Alchitry Cu (Lattice iCE40 HX8K-CB132) ---
    let ice40_opts = CompileOptions::for_target(TargetFamily::Ice40);
    for (name, compiled, expect_bram) in [
        ("gcd", spike::compile_gcd(&ice40_opts).unwrap(), false),
        (
            "dot_product",
            spike::compile_dot_product(&ice40_opts).unwrap(),
            true,
        ),
        (
            "fixed_mac",
            spike::compile_fixed_mac(&ice40_opts).unwrap(),
            false,
        ),
    ] {
        let sv_path = dir.join(format!("{name}_ice40.sv"));
        let json_path = dir.join(format!("{name}_ice40.json"));
        fs::write(&sv_path, compiled.combined_sv()).unwrap();

        let script = format!(
            "read_verilog -sv {}; synth_ice40 -top {name} -json {}; stat",
            sv_path.display(),
            json_path.display()
        );
        let log = run_yosys(&dir, &script);
        assert!(
            log.contains("SB_LUT4"),
            "expected SB_LUT4 cells in iCE40 synthesis of `{name}`"
        );
        if expect_bram {
            assert!(
                log.contains("SB_RAM40_4K"),
                "expected SB_RAM40_4K BRAM inference for `{name}` on iCE40:\n{log}"
            );
        }

        if tool_available("nextpnr-ice40") {
            let asc_path = dir.join(format!("{name}_ice40.asc"));
            let pnr = Command::new("nextpnr-ice40")
                .args(["--hx8k", "--package", "cb132", "--json"])
                .arg(&json_path)
                .args(["--asc"])
                .arg(&asc_path)
                .output()
                .expect("invoke nextpnr-ice40");
            let pnr_stderr = String::from_utf8_lossy(&pnr.stderr);
            assert!(
                pnr.status.success(),
                "nextpnr-ice40 failed for `{name}`:\n{pnr_stderr}"
            );
            for line in pnr_stderr.lines() {
                if line.contains("ICESTORM_LC:")
                    || line.contains("ICESTORM_RAM:")
                    || line.contains("Max frequency for clock")
                {
                    eprintln!("[Cu iCE40HX8K] {name}: {}", line.trim());
                }
            }
        }
    }

    // --- 2. Alchitry Au (Xilinx Artix-7) ---
    let artix7_opts = CompileOptions::for_target(TargetFamily::Artix7);
    for (name, compiled, expect_dsp, expect_bram) in [
        (
            "gcd",
            spike::compile_gcd(&artix7_opts).unwrap(),
            false,
            false,
        ),
        (
            "dot_product",
            spike::compile_dot_product(&artix7_opts).unwrap(),
            true,
            true,
        ),
        (
            "fixed_mac",
            spike::compile_fixed_mac(&artix7_opts).unwrap(),
            true,
            false,
        ),
    ] {
        let sv_path = dir.join(format!("{name}_xc7.sv"));
        fs::write(&sv_path, compiled.combined_sv()).unwrap();

        let script = format!(
            "read_verilog -sv {}; synth_xilinx -family xc7 -top {name}; stat",
            sv_path.display()
        );
        let log = run_yosys(&dir, &script);
        if expect_dsp {
            assert!(
                log.contains("DSP48E1"),
                "expected DSP48E1 inference for `{name}` on Artix-7:\n{log}"
            );
        }
        if expect_bram {
            assert!(
                log.contains("RAMB18E1") || log.contains("RAMB36E1"),
                "expected RAMB18E1/RAMB36E1 BRAM inference for `{name}` on Artix-7:\n{log}"
            );
        }
        for line in log.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("LUT")
                || trimmed.starts_with("FD")
                || trimmed.starts_with("DSP48E1")
                || trimmed.starts_with("RAMB")
                || trimmed.starts_with("Number of cells:")
            {
                eprintln!("[Au Artix-7] {name}: {trimmed}");
            }
        }
    }

    let _ = fs::remove_dir_all(&dir);
}
