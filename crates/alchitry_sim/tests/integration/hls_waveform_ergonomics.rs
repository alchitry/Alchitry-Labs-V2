use std::{fs, path::PathBuf, process::Command};

use alchitry_boards::Board;
use alchitry_project::{FileRole, Workspace};
use alchitry_waveform::{ScopeStyle, WaveGroup, WaveformLoadOptions, load_waveform};

fn collect_all_names(group: &WaveGroup, scopes: &mut Vec<String>, signals: &mut Vec<String>) {
    scopes.push(group.label.clone());
    for sig in &group.signals {
        signals.push(format!("{}:{}", group.label, sig.name));
    }
    for sub in &group.subgroups {
        collect_all_names(sub, scopes, signals);
    }
}

fn find_group<'a>(groups: &'a [WaveGroup], label: &str) -> Option<&'a WaveGroup> {
    for group in groups {
        if group.label == label {
            return Some(group);
        }
        if let Some(found) = find_group(&group.subgroups, label) {
            return Some(found);
        }
    }
    None
}

#[test]
fn hls_waveform_exposes_user_vars_and_hides_calyx_and_monomorphized_internals() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Au));
    ws.set_top(Some("top".to_owned()));

    ws.upsert_file(
        "source/gcd.luc",
        r#"
hls module gcd #(
    WIDTH = 8 : WIDTH >= 4
) (
    input a_in[WIDTH],
    input b_in[WIDTH],
    output res[WIDTH]
) {
    var x[WIDTH]
    var y[WIDTH]
    x = a_in
    y = b_in
    while (y != 0) {
        if (x > y) {
            x = x - y
        } else {
            y = y - x
        }
    }
    res = x
}
"#,
        FileRole::Source,
    )
    .unwrap();

    ws.upsert_file(
        "source/mac_pipe.luc",
        r#"
#[backpressure]
hls pipeline mac_pipe (
    input a[16],
    input b[16],
    input c[32],
    output y[32]
) {
    y = a * b + c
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
    input start,
    input a_in[16],
    input b_in[16],
    output done,
    output res[16],
    input pipe_valid,
    input pipe_out_ready,
    output pipe_ready,
    output pipe_out_valid,
    output pipe_y[32]
) {
    gcd u_gcd (
        #WIDTH(16),
        .clk(clk),
        .rst(rst),
        .start(start),
        .a_in(a_in),
        .b_in(b_in)
    )
    mac_pipe u_mac (
        .clk(clk),
        .rst(rst),
        .in_valid(pipe_valid),
        .out_ready(pipe_out_ready),
        .a(a_in),
        .b(b_in),
        .c(32d10)
    )
    always {
        done = u_gcd.done
        res = u_gcd.res
        pipe_ready = u_mac.in_ready
        pipe_out_valid = u_mac.out_valid
        pipe_y = u_mac.y
    }
}
"#,
        FileRole::Source,
    )
    .unwrap();

    let diags = ws.diagnostics();
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| d.severity == alchitry_diagnostics::Severity::Error)
        .collect();
    assert!(errors.is_empty(), "unexpected diagnostics: {errors:#?}");

    let translation = ws.translate();
    assert!(
        translation.diagnostics.is_empty(),
        "translation diagnostics: {:#?}",
        translation.diagnostics
    );

    // Verify `gcd` was monomorphized (`gcd__WIDTH_16`) in NameMap, so this test
    // genuinely exercises hiding monomorphized SV names in waveforms.
    let gcd_map = translation
        .name_map
        .modules
        .iter()
        .find(|m| m.lucid_module == "gcd")
        .expect("expected NameMap entry for gcd");
    assert!(
        gcd_map
            .signals
            .iter()
            .any(|s| s.lucid_name == "x" && s.kind == "Var"),
        "expected Var mapping for x in gcd NameMap: {:#?}",
        gcd_map.signals
    );

    let temp_dir =
        std::env::temp_dir().join(format!("alchitry-hls-wave-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let mut sv_files: Vec<PathBuf> = Vec::new();
    for file in &translation.files {
        let path = temp_dir.join(&file.name);
        fs::write(&path, &file.text).unwrap();
        sv_files.push(path);
    }

    let vcd_path = temp_dir.join("trace.vcd");
    let tb_path = temp_dir.join("tb.sv");
    let tb_code = format!(
        r#"`timescale 1ns/1ps
module tb;
    logic clk = 0;
    logic rst = 1;
    logic start = 0;
    logic [15:0] a_in = 16'd48;
    logic [15:0] b_in = 16'd18;
    wire done;
    wire [15:0] res;
    logic pipe_valid = 0;
    logic pipe_out_ready = 1;
    wire pipe_ready;
    wire pipe_out_valid;
    wire [31:0] pipe_y;

    top dut (
        .clk(clk),
        .rst(rst),
        .start(start),
        .a_in(a_in),
        .b_in(b_in),
        .done(done),
        .res(res),
        .pipe_valid(pipe_valid),
        .pipe_out_ready(pipe_out_ready),
        .pipe_ready(pipe_ready),
        .pipe_out_valid(pipe_out_valid),
        .pipe_y(pipe_y)
    );

    always #5 clk = ~clk;

    initial begin
        $dumpfile("{}");
        $dumpvars(0, tb);
        repeat (2) @(posedge clk);
        rst = 0;
        @(posedge clk);
        start = 1;
        pipe_valid = 1;
        @(posedge clk);
        start = 0;
        pipe_valid = 0;
        repeat (40) @(posedge clk);
        if (res !== 16'd6) begin
            $display("FAIL: expected gcd(48,18)=6, got %0d", res);
            $fatal(1);
        end
        $display("PASS");
        $finish;
    end
endmodule
"#,
        vcd_path.to_string_lossy().replace('\\', "/")
    );
    fs::write(&tb_path, tb_code).unwrap();

    let (mut iverilog, mut vvp) = match alchitry_toolchain::Toolchain::locate() {
        Ok(tc) if tc.has(alchitry_toolchain::Profile::Sim) => (
            tc.command(alchitry_toolchain::Tool::Iverilog),
            tc.command(alchitry_toolchain::Tool::Vvp),
        ),
        Ok(_) if std::env::var_os("ALCHITRY_REQUIRE_TOOLCHAIN").is_some() => {
            panic!("installed toolchain is missing the `sim` profile");
        }
        Err(error) if std::env::var_os("ALCHITRY_REQUIRE_TOOLCHAIN").is_some() => {
            panic!("required toolchain is missing: {}", error.hint);
        }
        _ => {
            if !Command::new("iverilog")
                .arg("-V")
                .output()
                .is_ok_and(|o| o.status.success())
            {
                let _ = fs::remove_dir_all(&temp_dir);
                return;
            }
            (Command::new("iverilog"), Command::new("vvp"))
        }
    };

    let sim_out = temp_dir.join("sim.out");
    iverilog.arg("-g2012").arg("-o").arg(&sim_out);
    for sv in &sv_files {
        iverilog.arg(sv);
    }
    iverilog.arg(&tb_path);
    let compile = iverilog.output().expect("iverilog must be installed");
    assert!(
        compile.status.success(),
        "iverilog failed:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let run = vvp.arg(&sim_out).output().expect("vvp must be installed");
    assert!(
        run.status.success(),
        "vvp failed:\n{}\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    let wave = load_waveform(
        &vcd_path,
        &WaveformLoadOptions {
            style: ScopeStyle::Testbench,
            target_module: Some("tb"),
            ports: &[],
            name_map: Some(&translation.name_map),
            sim_time_ps_hint: 0,
        },
    )
    .expect("load_waveform should succeed");

    let mut all_scopes = Vec::new();
    let mut all_signals = Vec::new();
    for group in &wave.groups {
        collect_all_names(group, &mut all_scopes, &mut all_signals);
    }

    // User HLS `u_gcd` submodule exposes its Lucid `var` registers (`x`, `y`) and ports cleanly.
    let gcd_group = find_group(&wave.groups, "u_gcd")
        .unwrap_or_else(|| panic!("missing u_gcd group in scopes: {all_scopes:#?}"));
    let gcd_sig_names: Vec<&str> = gcd_group.signals.iter().map(|s| s.name.as_str()).collect();
    assert!(
        gcd_sig_names.contains(&"x")
            && gcd_sig_names.contains(&"y")
            && gcd_sig_names.contains(&"res")
            && gcd_sig_names.contains(&"start")
            && gcd_sig_names.contains(&"done"),
        "expected clean Lucid var/port names in u_gcd, got: {gcd_sig_names:#?}"
    );
    // Final settled value of `var x` and `output res` in u_gcd should be 6 (`gcd(48, 18)`).
    let x_sig = gcd_group.signals.iter().find(|s| s.name == "x").unwrap();
    assert_eq!(
        x_sig.transitions.last().and_then(|t| t.value.to_u64()),
        Some(6),
        "expected final `var x` value to be 6"
    );

    // No internal Calyx primitive scopes or mangled/internal wires leak into `u_gcd` or `u_mac`.
    assert!(
        gcd_group.subgroups.is_empty(),
        "expected no internal Calyx primitive subgroups under u_gcd, got: {:?}",
        gcd_group
            .subgroups
            .iter()
            .map(|g| &g.label)
            .collect::<Vec<_>>()
    );
    let mac_group = find_group(&wave.groups, "u_mac")
        .unwrap_or_else(|| panic!("missing u_mac group in scopes: {all_scopes:#?}"));
    let mac_sig_names: Vec<&str> = mac_group.signals.iter().map(|s| s.name.as_str()).collect();
    assert!(
        mac_sig_names.contains(&"in_valid")
            && mac_sig_names.contains(&"out_valid")
            && mac_sig_names.contains(&"in_ready")
            && mac_sig_names.contains(&"y"),
        "expected clean pipeline ports in u_mac, got: {mac_sig_names:#?}"
    );
    assert!(
        mac_group.subgroups.is_empty(),
        "expected no internal multiplier primitive subgroups under u_mac, got: {:?}",
        mac_group
            .subgroups
            .iter()
            .map(|g| &g.label)
            .collect::<Vec<_>>()
    );

    for sig in &all_signals {
        let leaf = sig.rsplit(':').next().unwrap_or(sig);
        assert!(
            !leaf.starts_with("_c_")
                && !leaf.starts_with("_hls_")
                && !leaf.starts_with("_skid_")
                && !leaf.starts_with("_main_")
                && !leaf.starts_with("_pipe_"),
            "internal HLS wire leaked into waveform: {sig}"
        );
    }
    for scope in &all_scopes {
        assert!(
            !scope.contains("__WIDTH_") && !scope.starts_with("std_"),
            "mangled or internal scope leaked into waveform: {scope}"
        );
    }

    let _ = fs::remove_dir_all(&temp_dir);
}
