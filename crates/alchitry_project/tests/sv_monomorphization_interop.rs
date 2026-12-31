use std::{fs, path::PathBuf, process::Command};

use alchitry_diagnostics::{FileId, Severity};
use alchitry_project::{FileRole, Workspace};
use lucid_sv::TranslateOptions;
use sv_adapter::{SvOptions, SvSource, analyze};

fn assert_sv_and_lucid_clean(sv_files: &[(&str, &str)], translated: &lucid_sv::Translation) {
    let trans_errors: Vec<_> = translated
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(
        trans_errors.is_empty(),
        "translator errors: {trans_errors:#?}"
    );

    let mut sources = Vec::new();
    let mut id = 100u32;
    for (name, text) in sv_files {
        sources.push(SvSource {
            file: FileId(id),
            path: PathBuf::from(name),
            text: (*text).to_owned(),
        });
        id += 1;
    }
    for file in &translated.files {
        sources.push(SvSource {
            file: FileId(id),
            path: PathBuf::from(&file.name),
            text: file.text.clone(),
        });
        id += 1;
    }
    let analysis = analyze(
        &sources,
        &[],
        &SvOptions {
            lint: false,
            ..SvOptions::default()
        },
    );
    let errors: Vec<_> = analysis
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(
        errors.is_empty(),
        "astli errors:\n{errors:#?}\n\nfiles:\n{}",
        sources
            .iter()
            .map(|s| format!("--- {} ---\n{}", s.path.display(), s.text))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

fn run_iverilog_sim(
    test_name: &str,
    top_tb: &str,
    sv_files: &[(&str, &str)],
    translated: &lucid_sv::Translation,
    extra_tb: Option<(&str, &str)>,
) {
    if !Command::new("iverilog")
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return;
    }
    let dir = std::env::temp_dir().join(format!(
        "alchitry_mono_sim_{}_{test_name}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let mut paths = Vec::new();
    for file in &translated.files {
        let p = dir.join(&file.name);
        fs::write(&p, &file.text).unwrap();
        paths.push(p);
    }
    for (name, text) in sv_files {
        let p = dir.join(name);
        fs::write(&p, text).unwrap();
        paths.push(p);
    }
    if let Some((name, text)) = extra_tb {
        let p = dir.join(name);
        fs::write(&p, text).unwrap();
        paths.push(p);
    }

    let vvp_out = dir.join("sim.vvp");
    let compile = Command::new("iverilog")
        .args(["-g2012", "-s", top_tb, "-o"])
        .arg(&vvp_out)
        .args(&paths)
        .output()
        .expect("run iverilog");
    assert!(
        compile.status.success(),
        "iverilog failed for {test_name}:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr)
    );

    let run = Command::new("vvp").arg(&vvp_out).output().expect("run vvp");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && stdout.contains("PASS") && !stdout.contains("FAIL"),
        "vvp simulation failed for {test_name}:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let _ = fs::remove_dir_all(&dir);
}

fn run_yosys_synth(
    test_name: &str,
    top: &str,
    sv_files: &[(&str, &str)],
    translated: &lucid_sv::Translation,
) {
    if !Command::new("yosys")
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return;
    }
    let dir = std::env::temp_dir().join(format!(
        "alchitry_mono_yosys_{}_{test_name}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let mut read_cmds = Vec::new();
    for file in &translated.files {
        let p = dir.join(&file.name);
        fs::write(&p, &file.text).unwrap();
        read_cmds.push(format!("read_verilog -sv {}", p.display()));
    }
    for (name, text) in sv_files {
        let p = dir.join(name);
        fs::write(&p, text).unwrap();
        read_cmds.push(format!("read_verilog -sv {}", p.display()));
    }
    let script = format!(
        "{}; hierarchy -check -top {top}; proc; opt; check -assert",
        read_cmds.join("; ")
    );
    let out = Command::new("yosys")
        .args(["-q", "-p", &script])
        .output()
        .expect("run yosys");
    assert!(
        out.status.success(),
        "yosys synthesis failed for {test_name}:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

fn run_verilator_lint(
    test_name: &str,
    top: &str,
    sv_files: &[(&str, &str)],
    translated: &lucid_sv::Translation,
) {
    if !Command::new("verilator")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return;
    }
    let dir = std::env::temp_dir().join(format!(
        "alchitry_mono_verilator_{}_{test_name}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let mut paths = Vec::new();
    for file in &translated.files {
        let p = dir.join(&file.name);
        fs::write(&p, &file.text).unwrap();
        paths.push(p);
    }
    for (name, text) in sv_files {
        let p = dir.join(name);
        fs::write(&p, text).unwrap();
        paths.push(p);
    }

    let out = Command::new("verilator")
        .args([
            "--lint-only",
            "-Wno-WIDTHEXPAND",
            "-Wno-WIDTHTRUNC",
            "--top-module",
            top,
        ])
        .args(&paths)
        .output()
        .expect("run verilator");
    assert!(
        out.status.success(),
        "verilator lint failed for {test_name}:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unmodified_sv_calls_trivial_generic_lucid_directly_without_wrapper() {
    let lucid = r#"
module id_tag #(ID = 8h42, WIDTH = 8) (
    input clk,
    input data[WIDTH],
    output out[WIDTH],
    output tag[8]
) {
    dff q[WIDTH] (.clk(clk))
    always {
        q.d = data
        out = q.q
        tag = ID
    }
}
"#;
    let sv_top = r#"
module sv_top (
    input logic clk,
    input logic [3:0] d4,
    input logic [7:0] d8,
    output logic [3:0] q4,
    output logic [7:0] q8,
    output logic [7:0] t4,
    output logic [7:0] t8
);
    id_tag #(.ID(8'hA5), .WIDTH(4)) u4 (.clk(clk), .data(d4), .out(q4), .tag(t4));
    id_tag #(.ID(8'h3C), .WIDTH(8)) u8 (.clk(clk), .data(d8), .out(q8), .tag(t8));
endmodule
"#;
    let tb = r#"
module tb;
    logic clk = 0;
    logic [3:0] d4 = 4'h9, q4;
    logic [7:0] d8 = 8'h5E, q8, t4, t8;
    sv_top dut (.*);
    always #5 clk = ~clk;
    initial begin
        @(posedge clk);
        #1;
        if (q4 !== 4'h9 || q8 !== 8'h5E || t4 !== 8'hA5 || t8 !== 8'h3C) begin
            $display("FAIL q4=%h q8=%h t4=%h t8=%h", q4, q8, t4, t8);
            $finish;
        end
        $display("PASS");
        $finish;
    end
endmodule
"#;

    let mut ws = Workspace::new();
    ws.set_lint_enabled(false);
    ws.upsert_file("source/id_tag.luc", lucid, FileRole::Source)
        .unwrap();
    ws.upsert_file("source/sv_top.sv", sv_top, FileRole::Source)
        .unwrap();
    ws.set_top(Some("sv_top".to_owned()));
    let diags = ws.diagnostics();
    assert!(
        diags.iter().all(|d| d.severity != Severity::Error),
        "diagnostics: {diags:#?}"
    );

    let translated = ws.translate();
    assert_eq!(translated.files.len(), 1, "{:#?}", translated.files);
    assert_eq!(translated.files[0].name, "id_tag.sv");
    assert!(translated.files[0].text.contains("module id_tag #("));
    assert!(!translated.files[0].text.contains("generate"));

    assert_sv_and_lucid_clean(&[("sv_top.sv", sv_top)], &translated);
    run_iverilog_sim(
        "trivial_generic",
        "tb",
        &[("sv_top.sv", sv_top)],
        &translated,
        Some(("tb.sv", tb)),
    );
    run_verilator_lint(
        "trivial_generic",
        "sv_top",
        &[("sv_top.sv", sv_top)],
        &translated,
    );
    run_yosys_synth(
        "trivial_generic",
        "sv_top",
        &[("sv_top.sv", sv_top)],
        &translated,
    );
}

#[test]
fn unmodified_sv_calls_monomorphized_lucid_named_positional_default_and_generate_for() {
    let lucid = r#"
module scale_acc #(WIDTH = 4 : WIDTH > 0, DEPTH = WIDTH * 2) (
    input x[WIDTH],
    output y[DEPTH],
    output w[$clog2(DEPTH)]
) {
    always {
        if (WIDTH > 4) {
            y = c{x, ~x}
        } else {
            y = c{x, x}
        }
        w = WIDTH
    }
}
"#;
    let sv_top = r#"
module sv_top (
    input logic [5:0] x6,
    input logic [4:0] x5,
    input logic [3:0] x4,
    input logic [2:0] x3,
    output logic [11:0] y6,
    output logic [3:0] w6,
    output logic [9:0] y5,
    output logic [3:0] w5,
    output logic [7:0] y4,
    output logic [2:0] w4,
    output logic [5:0] y3,
    output logic [2:0] w3
);
    // Named override (dependent DEPTH = 12)
    scale_acc #(.WIDTH(6)) u_named (.x(x6), .y(y6), .w(w6));
    // Positional override (dependent DEPTH = 10)
    scale_acc #(5) u_pos (.x(x5), .y(y5), .w(w5));
    // Default (WIDTH = 4, DEPTH = 8)
    scale_acc u_def (.x(x4), .y(y4), .w(w4));
    // Generate-for loop producing WIDTH = 3 (and WIDTH = 4)
    genvar i;
    generate
        for (i = 0; i < 1; i = i + 1) begin : g_loop
            scale_acc #(.WIDTH(3 + i)) u_gen (.x(x3), .y(y3), .w(w3));
        end
    endgenerate
endmodule
"#;
    let tb = r#"
module tb;
    logic [5:0] x6 = 6'b101100;
    logic [4:0] x5 = 5'b10101;
    logic [3:0] x4 = 4'b1100;
    logic [2:0] x3 = 3'b101;
    logic [11:0] y6;
    logic [3:0] w6;
    logic [9:0] y5;
    logic [3:0] w5;
    logic [7:0] y4;
    logic [2:0] w4;
    logic [5:0] y3;
    logic [2:0] w3;
    sv_top dut (.*);
    initial begin
        #1;
        if (y6 !== {x6, ~x6} || w6 !== 4'd6) begin
            $display("FAIL named y6=%b w6=%d", y6, w6); $finish;
        end
        if (y5 !== {x5, ~x5} || w5 !== 4'd5) begin
            $display("FAIL pos y5=%b w5=%d", y5, w5); $finish;
        end
        if (y4 !== {x4, x4} || w4 !== 3'd4) begin
            $display("FAIL def y4=%b w4=%d", y4, w4); $finish;
        end
        if (y3 !== {x3, x3} || w3 !== 3'd3) begin
            $display("FAIL gen y3=%b w3=%d", y3, w3); $finish;
        end
        $display("PASS");
        $finish;
    end
endmodule
"#;

    let mut ws = Workspace::new();
    ws.set_lint_enabled(false);
    ws.upsert_file("source/scale_acc.luc", lucid, FileRole::Source)
        .unwrap();
    ws.upsert_file("source/sv_top.sv", sv_top, FileRole::Source)
        .unwrap();
    ws.set_top(Some("sv_top".to_owned()));
    let diags = ws.diagnostics();
    assert!(
        diags.iter().all(|d| d.severity != Severity::Error),
        "diagnostics: {diags:#?}"
    );

    let translated = ws.translate();
    let wrapper = translated
        .files
        .iter()
        .find(|f| f.name == "scale_acc.sv")
        .expect("scale_acc.sv wrapper");
    assert!(
        wrapper.text.contains("scale_acc__WIDTH_6__DEPTH_12"),
        "{}",
        wrapper.text
    );
    assert!(
        wrapper.text.contains("scale_acc__WIDTH_5__DEPTH_10"),
        "{}",
        wrapper.text
    );
    assert!(
        wrapper.text.contains("scale_acc__WIDTH_4__DEPTH_8"),
        "{}",
        wrapper.text
    );
    assert!(
        wrapper.text.contains("scale_acc__WIDTH_3__DEPTH_6"),
        "{}",
        wrapper.text
    );

    // Waveform transparency: every specialization maps back to `scale_acc`.
    let mapped_count = translated
        .name_map
        .modules
        .iter()
        .filter(|m| m.lucid_module == "scale_acc")
        .count();
    assert_eq!(mapped_count, 4, "{:#?}", translated.name_map.modules);

    assert_sv_and_lucid_clean(&[("sv_top.sv", sv_top)], &translated);
    run_iverilog_sim(
        "sv_wrapper_all_forms",
        "tb",
        &[("sv_top.sv", sv_top)],
        &translated,
        Some(("tb.sv", tb)),
    );
    run_verilator_lint(
        "sv_wrapper_all_forms",
        "sv_top",
        &[("sv_top.sv", sv_top)],
        &translated,
    );
    run_yosys_synth(
        "sv_wrapper_all_forms",
        "sv_top",
        &[("sv_top.sv", sv_top)],
        &translated,
    );
}

#[test]
fn lucid_to_sv_to_lucid_chain_discovers_transitive_specializations() {
    let lucid = r#"
module scale_acc #(WIDTH = 4 : WIDTH > 0, DEPTH = WIDTH * 2) (
    input x[WIDTH],
    output y[DEPTH]
) {
    always {
        if (WIDTH > 6) {
            y = c{x, ~x}
        } else {
            y = c{x, x}
        }
    }
}

module top (
    input a[6],
    input b[8],
    output ya[12],
    output yb[16]
) {
    sv_bridge u_a (#W(6), .in_data(a), .out_data(ya))
    sv_bridge u_b (#W(8), .in_data(b), .out_data(yb))
}
"#;
    let sv_bridge = r#"
module sv_bridge #(parameter W = 4) (
    input logic [W-1:0] in_data,
    output logic [W*2-1:0] out_data
);
    scale_acc #(.WIDTH(W)) u_lucid (.x(in_data), .y(out_data));
endmodule
"#;
    let tb = r#"
module tb;
    logic [5:0] a = 6'b101010;
    logic [7:0] b = 8'b11001010;
    logic [11:0] ya;
    logic [15:0] yb;
    top dut (.*);
    initial begin
        #1;
        if (ya !== {a, a}) begin
            $display("FAIL ya=%b expected=%b", ya, {a, a}); $finish;
        end
        if (yb !== {b, ~b}) begin
            $display("FAIL yb=%b expected=%b", yb, {b, ~b}); $finish;
        end
        $display("PASS");
        $finish;
    end
endmodule
"#;

    let mut ws = Workspace::new();
    ws.set_lint_enabled(false);
    ws.upsert_file("source/design.luc", lucid, FileRole::Source)
        .unwrap();
    ws.upsert_file("source/sv_bridge.sv", sv_bridge, FileRole::Source)
        .unwrap();
    ws.set_top(Some("top".to_owned()));
    let diags = ws.diagnostics();
    assert!(
        diags.iter().all(|d| d.severity != Severity::Error),
        "diagnostics: {diags:#?}"
    );

    let translated = ws.translate();
    let wrapper = translated
        .files
        .iter()
        .find(|f| f.name == "scale_acc.sv")
        .expect("scale_acc.sv wrapper");
    assert!(
        wrapper.text.contains("scale_acc__WIDTH_6__DEPTH_12"),
        "{}",
        wrapper.text
    );
    assert!(
        wrapper.text.contains("scale_acc__WIDTH_8__DEPTH_16"),
        "{}",
        wrapper.text
    );
    // Default W=4 of sv_bridge is unused and must not pollute specializations.
    assert!(
        !wrapper.text.contains("scale_acc__WIDTH_4__DEPTH_8"),
        "{}",
        wrapper.text
    );

    assert_sv_and_lucid_clean(&[("sv_bridge.sv", sv_bridge)], &translated);
    run_iverilog_sim(
        "lucid_sv_lucid",
        "tb",
        &[("sv_bridge.sv", sv_bridge)],
        &translated,
        Some(("tb.sv", tb)),
    );
    run_verilator_lint(
        "lucid_sv_lucid",
        "top",
        &[("sv_bridge.sv", sv_bridge)],
        &translated,
    );
    run_yosys_synth(
        "lucid_sv_lucid",
        "top",
        &[("sv_bridge.sv", sv_bridge)],
        &translated,
    );
}

#[test]
fn unmodified_sv_testbench_discovers_monomorphized_lucid_in_simulation_mode() {
    let lucid = r#"
module scale_acc #(WIDTH = 4 : WIDTH > 0, DEPTH = WIDTH * 2) (
    input x[WIDTH],
    output y[DEPTH]
) {
    always {
        y = c{x, ~x}
    }
}
"#;
    let sv_tb = r#"
module scale_tb;
    logic [6:0] x = 7'b1011010;
    logic [13:0] y;
    scale_acc #(.WIDTH(7)) dut (.x(x), .y(y));
    initial begin
        #1;
        if (y !== {x, ~x}) begin
            $display("FAIL y=%b", y); $finish;
        end
        $display("PASS");
        $finish;
    end
endmodule
"#;

    let mut ws = Workspace::new();
    ws.set_lint_enabled(false);
    ws.upsert_file("source/scale_acc.luc", lucid, FileRole::Source)
        .unwrap();
    ws.upsert_file("tests/scale_tb.sv", sv_tb, FileRole::Test)
        .unwrap();
    let diags = ws.diagnostics();
    assert!(
        diags.iter().all(|d| d.severity != Severity::Error),
        "diagnostics: {diags:#?}"
    );

    let translated = ws.translate_with(&TranslateOptions {
        simulation: true,
        ..Default::default()
    });
    let wrapper = translated
        .files
        .iter()
        .find(|f| f.name == "scale_acc.sv")
        .expect("scale_acc.sv wrapper");
    assert!(
        wrapper.text.contains("scale_acc__WIDTH_7__DEPTH_14"),
        "{}",
        wrapper.text
    );

    assert_sv_and_lucid_clean(&[("scale_tb.sv", sv_tb)], &translated);
    run_iverilog_sim(
        "sv_tb_sim_mode",
        "scale_tb",
        &[("scale_tb.sv", sv_tb)],
        &translated,
        None,
    );
}

#[test]
fn wave_component_and_sv_tb_use_is_sim_defaults_in_simulation() {
    let library = alchitry_library::ComponentLibrary::default();
    let wave = library
        .find("LED Effects/wave.luc")
        .expect("embedded wave.luc component");
    let sv_tb = r#"
module wave_tb;
    logic clk = 0;
    logic rst = 0;
    logic [7:0] out;
    wave dut (.clk(clk), .rst(rst), .out(out));
    integer i, k, cnt[0:7];
    initial begin
        #1;
        // With simulation defaults (RES=3, CTR_LEN=9), 512 cycles is a full wave.
        for (k = 0; k < 8; k = k + 1) cnt[k] = 0;
        for (i = 0; i < 512; i = i + 1) begin
            clk = 1; #5;
            for (k = 0; k < 8; k = k + 1) if (out[k] === 1'b1) cnt[k] = cnt[k] + 1;
            clk = 0; #5;
        end
        for (k = 0; k < 8; k = k + 1) begin
            if (cnt[k] < 150 || cnt[k] > 300) begin
                $display("FAIL led[%0d] cnt=%0d", k, cnt[k]);
                $finish;
            end
        end
        $display("PASS");
        $finish;
    end
endmodule
"#;

    let mut ws = Workspace::new();
    ws.set_lint_enabled(false);
    ws.upsert_file("source/wave.luc", wave.text, FileRole::Library)
        .unwrap();
    ws.upsert_file("tests/wave_tb.sv", sv_tb, FileRole::Test)
        .unwrap();

    let sim = ws.translate_with(&TranslateOptions {
        simulation: true,
        ..Default::default()
    });
    assert!(
        sim.files
            .iter()
            .any(|f| f.name == "wave__RES_3__CTR_LEN_9__OUT_SIZE_8.sv"),
        "expected sim wave specialization, got: {:?}",
        sim.files.iter().map(|f| &f.name).collect::<Vec<_>>()
    );
    let wrapper = sim
        .files
        .iter()
        .find(|f| f.name == "wave.sv")
        .expect("wave.sv wrapper");
    assert!(
        wrapper.text.contains("wave__RES_3__CTR_LEN_9__OUT_SIZE_8"),
        "{}",
        wrapper.text
    );

    assert_sv_and_lucid_clean(&[("wave_tb.sv", sv_tb)], &sim);
    run_iverilog_sim(
        "wave_sv_tb_sim_mode",
        "wave_tb",
        &[("wave_tb.sv", sv_tb)],
        &sim,
        None,
    );
}
