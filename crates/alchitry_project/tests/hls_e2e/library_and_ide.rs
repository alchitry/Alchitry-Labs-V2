use std::{fs, path::PathBuf, process::Command};

use alchitry_boards::Board;
use alchitry_diagnostics::Severity;
use alchitry_project::{FileRole, Workspace};
use alchitry_toolchain::{Profile, Tool, Toolchain};
use text_size::TextSize;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "alchitry-hls-lib-test-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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
    if Command::new(fallback_bin)
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return Some(Command::new(fallback_bin));
    }
    None
}

fn assert_no_errors(ws: &mut Workspace) {
    let errors: Vec<_> = ws
        .diagnostics()
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "unexpected diagnostics: {errors:#?}");
}

fn simulate_sv(files: &[lucid_sv::SvFile], tb_sv: &str, tag: &str) {
    let Some(mut iverilog) = tool_command(Tool::Iverilog, Profile::Sim, "iverilog") else {
        return;
    };
    let Some(mut vvp) = tool_command(Tool::Vvp, Profile::Sim, "vvp") else {
        return;
    };
    let dir = TempDir::new(tag);
    let mut sv_paths = Vec::new();
    for file in files {
        let path = dir.0.join(&file.name);
        fs::write(&path, &file.text).unwrap();
        sv_paths.push(path);
    }
    let tb_path = dir.0.join("tb.sv");
    fs::write(&tb_path, tb_sv).unwrap();
    let sim_out = dir.0.join("sim.out");

    iverilog.arg("-g2012").arg("-o").arg(&sim_out);
    for p in &sv_paths {
        iverilog.arg(p);
    }
    iverilog.arg(&tb_path);
    let compile = iverilog.output().expect("iverilog must be available");
    assert!(
        compile.status.success(),
        "iverilog failed for {tag}:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let run = vvp.arg(&sim_out).output().expect("vvp must be available");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && stdout.contains("PASS"),
        "vvp failed for {tag}:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

fn yosys_synth_check(files: &[lucid_sv::SvFile], top: &str, board: Board, tag: &str) {
    let (profile, synth_cmd) = match board.family() {
        alchitry_boards::FpgaFamily::Ice40 => (Profile::Ice40, format!("synth_ice40 -top {top}")),
        alchitry_boards::FpgaFamily::Artix7 => (
            Profile::Artix7,
            format!("synth_xilinx -family xc7 -run begin:map_ffs -top {top}"),
        ),
    };
    let Some(mut yosys) = tool_command(Tool::Yosys, profile, "yosys") else {
        return;
    };
    let dir = TempDir::new(tag);
    let mut read_cmds = Vec::new();
    for file in files {
        let path = dir.0.join(&file.name);
        fs::write(&path, &file.text).unwrap();
        let normalized = path.to_string_lossy().replace('\\', "/");
        read_cmds.push(format!("read_verilog -sv \"{normalized}\""));
    }
    let script = format!("{}; {synth_cmd}", read_cmds.join("; "));
    let out = yosys
        .arg("-q")
        .arg("-p")
        .arg(&script)
        .output()
        .expect("yosys must be available");
    assert!(
        out.status.success(),
        "yosys {synth_cmd} failed for {tag}:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn yosys_elab_check(files: &[lucid_sv::SvFile], top: &str, tag: &str) {
    let Some(mut yosys) = tool_command(Tool::Yosys, Profile::Ice40, "yosys") else {
        return;
    };
    let dir = TempDir::new(tag);
    let mut read_cmds = Vec::new();
    for file in files {
        let path = dir.0.join(&file.name);
        fs::write(&path, &file.text).unwrap();
        let normalized = path.to_string_lossy().replace('\\', "/");
        read_cmds.push(format!("read_verilog -sv \"{normalized}\""));
    }
    let script = format!(
        "{}; hierarchy -check -top {top}; proc; check",
        read_cmds.join("; ")
    );
    let out = yosys
        .arg("-q")
        .arg("-p")
        .arg(&script)
        .output()
        .expect("yosys must be available");
    assert!(
        out.status.success(),
        "yosys elab check failed for {tag}:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

const REG_INIT_SEQUENCER_SRC: &str = r#"hls module hls_reg_init_sequencer #(
    NUM_REGS = 8 : NUM_REGS >= 1
)(
    mem reg_addr[NUM_REGS][8],
    mem reg_data[NUM_REGS][8],
    input tx_busy,
    output tx_start,
    output tx_addr[8],
    output tx_data[8],
    output sent_count[8]
) {
    var count[8]
    var cur_addr[8]
    var cur_data[8]

    tx_start = 0
    tx_addr = 0
    tx_data = 0
    count = 0

    for (i, NUM_REGS) {
        while (tx_busy != 0) {
            tx_start = 0
        }
        cur_addr = reg_addr[i]
        cur_data = reg_data[i]
        tx_addr = cur_addr
        tx_data = cur_data
        tx_start = 1
        tx_start = 0
        while (tx_busy != 0) {
            tx_start = 0
        }
        count = count + 1
    }

    sent_count = count
}
"#;

const DOT_PRODUCT_SRC: &str = r#"hls module hls_dot_product #(
    WIDTH = 16 : WIDTH >= 4,
    LEN = 16 : LEN >= 1
)(
    mem a[LEN][WIDTH],
    mem b[LEN][WIDTH],
    output acc_out[WIDTH * 2]
) {
    var acc[WIDTH * 2]

    acc = 0
    pipeline for (i, LEN) {
        acc = acc + a[i] * b[i]
    }
    acc_out = acc
}
"#;

const FIR_FILTER_SRC: &str = r#"hls module hls_fir_filter #(
    TAPS = 8 : TAPS >= 1
)(
    signed fixed<8, 8> mem samples[TAPS],
    signed fixed<8, 8> mem coeffs[TAPS],
    signed fixed<16, 8> output y_out
) {
    signed fixed<16, 8> var acc

    acc = 0.0
    pipeline for (i, TAPS) {
        acc = acc + samples[i] * coeffs[i]
    }
    y_out = acc
}
"#;

#[test]
fn hls_reg_init_sequencer_and_kernels_simulate_and_synth_on_cu_and_au() {
    let tb = r#"`timescale 1ns/1ps
module tb;
    logic clk = 0;
    logic rst = 1;
    logic start = 0;
    wire done, busy;
    wire [2:0] reg_addr_addr, reg_data_addr;
    logic [7:0] reg_addr_rdata = 0, reg_data_rdata = 0;
    wire [7:0] reg_addr_wdata, reg_data_wdata;
    wire reg_addr_we, reg_addr_ce, reg_data_we, reg_data_ce;
    logic tx_busy = 0;
    wire tx_start;
    wire [7:0] tx_addr, tx_data, sent_count;

    logic [7:0] addrs [0:7];
    logic [7:0] datas [0:7];
    int tx_idx = 0;
    int tx_wait = 0;

    hls_reg_init_sequencer dut (
        .clk(clk), .rst(rst), .start(start), .done(done), .busy(busy),
        .reg_addr_addr(reg_addr_addr), .reg_addr_rdata(reg_addr_rdata),
        .reg_addr_wdata(reg_addr_wdata), .reg_addr_we(reg_addr_we), .reg_addr_ce(reg_addr_ce),
        .reg_data_addr(reg_data_addr), .reg_data_rdata(reg_data_rdata),
        .reg_data_wdata(reg_data_wdata), .reg_data_we(reg_data_we), .reg_data_ce(reg_data_ce),
        .tx_busy(tx_busy), .tx_start(tx_start), .tx_addr(tx_addr),
        .tx_data(tx_data), .sent_count(sent_count)
    );

    always #5 clk = ~clk;

    always @(posedge clk) begin
        if (reg_addr_ce) reg_addr_rdata <= addrs[reg_addr_addr];
        if (reg_data_ce) reg_data_rdata <= datas[reg_data_addr];
        if (tx_start && !tx_busy) begin
            if (tx_addr !== addrs[tx_idx] || tx_data !== datas[tx_idx]) begin
                $display("FAIL idx %0d: got (%h,%h) expected (%h,%h)",
                    tx_idx, tx_addr, tx_data, addrs[tx_idx], datas[tx_idx]);
                $fatal(1);
            end
            tx_idx <= tx_idx + 1;
            tx_busy <= 1;
            tx_wait <= 3;
        end else if (tx_wait > 0) begin
            tx_wait <= tx_wait - 1;
            if (tx_wait == 1) tx_busy <= 0;
        end
    end

    initial begin
        for (int k = 0; k < 8; k++) begin
            addrs[k] = 8'h10 + k[7:0];
            datas[k] = 8'hA0 + k[7:0];
        end
        repeat (2) @(posedge clk);
        rst = 0;
        @(posedge clk);
        start = 1;
        @(posedge clk);
        start = 0;
        for (int cyc = 0; cyc < 300; cyc++) begin
            @(posedge clk);
            if (done) begin
                if (sent_count !== 8'd8 || tx_idx !== 8) begin
                    $display("FAIL: sent_count=%0d tx_idx=%0d", sent_count, tx_idx);
                    $fatal(1);
                end
                $display("PASS");
                $finish;
            end
        end
        $display("FAIL: timeout");
        $fatal(1);
    end
endmodule
"#;

    // 1. Simulate and synthesize `hls_reg_init_sequencer` on both Cu and Au in parallel.
    std::thread::scope(|scope| {
        for board in [Board::Cu, Board::Au] {
            scope.spawn(move || {
                let mut ws = Workspace::new_empty();
                ws.set_board(Some(board));
                ws.set_top(Some("hls_reg_init_sequencer".to_owned()));
                ws.upsert_file(
                    "source/hls_reg_init_sequencer.luc",
                    REG_INIT_SEQUENCER_SRC,
                    FileRole::Source,
                )
                .unwrap();
                assert_no_errors(&mut ws);
                let tr = ws.translate();
                assert!(tr.diagnostics.is_empty(), "{:#?}", tr.diagnostics);
                simulate_sv(&tr.files, tb, "reg-init-seq");
                yosys_synth_check(&tr.files, "hls_reg_init_sequencer", board, "reg-init-synth");
            });
        }

        // 2. Verify `hls_dot_product` and `hls_fir_filter` schedule at II = 1 and elaborate cleanly.
        //    (Cu `synth_ice40` and Au `synth_xilinx -run begin:map_ffs` are covered in
        //    `hls_e2e::end_to_end` and `hls_e2e::phase2_pipelining`, with full Xilinx `abc9`
        //    techmapping verified on GCD and `mac_pipe`.)
        for (src, top_name) in [
            (DOT_PRODUCT_SRC, "hls_dot_product"),
            (FIR_FILTER_SRC, "hls_fir_filter"),
        ] {
            scope.spawn(move || {
                for board in [Board::Cu, Board::Au] {
                    let mut ws = Workspace::new_empty();
                    ws.set_board(Some(board));
                    ws.set_top(Some(top_name.to_owned()));
                    let file_id = ws
                        .upsert_file(format!("source/{top_name}.luc"), src, FileRole::Source)
                        .unwrap();
                    assert_no_errors(&mut ws);

                    let hints = ws.inlay_hints(file_id, None);
                    assert!(
                        hints.iter().any(|h| h.label.contains("pipelined: II = 1")),
                        "expected II=1 inlay hint for {top_name} on {board}, got: {hints:#?}"
                    );

                    let tr = ws.translate();
                    assert!(tr.diagnostics.is_empty(), "{:#?}", tr.diagnostics);
                    yosys_elab_check(&tr.files, top_name, top_name);
                }
            });
        }
    });
}

#[test]
fn workspace_hls_inlay_hints_and_hover_cache_and_react_to_board_switches() {
    let mut ws = Workspace::new_empty();
    ws.set_board(Some(Board::Au));
    ws.set_top(Some("top".to_owned()));

    let pipe_src = r#"#[target_freq("100MHz")]
hls pipeline deep_pipe (
    input a[16],
    input b[16],
    input c[16],
    input d[16],
    input e[16],
    input f[16],
    input g[16],
    input h[16],
    output y[16]
) {
    sig s1[16] = a + b
    sig s2[16] = s1 + c
    sig s3[16] = s2 + d
    sig s4[16] = s3 + e
    sig s5[16] = s4 + f
    sig s6[16] = s5 + g
    y = s6 + h
}
"#;
    let top_src = r#"module top (
    input clk,
    input rst,
    input en,
    input x[16],
    output valid,
    output y[16]
) {
    deep_pipe u_pipe (
        .clk(clk),
        .rst(rst),
        .in_valid(en),
        .a(x), .b(x), .c(x), .d(x), .e(x), .f(x), .g(x), .h(x)
    )
    always {
        valid = u_pipe.out_valid
        y = u_pipe.y
    }
}
"#;

    let pipe_file = ws
        .upsert_file("source/deep_pipe.luc", pipe_src, FileRole::Source)
        .unwrap();
    let top_file = ws
        .upsert_file("source/top.luc", top_src, FileRole::Source)
        .unwrap();
    assert_no_errors(&mut ws);

    // Non-HLS RTL file produces zero inlay hints.
    assert!(ws.inlay_hints(top_file, None).is_empty());

    // Hovering `deep_pipe` at its RTL instantiation site shows its HLS schedule summary.
    let inst_offset = TextSize::from(top_src.find("deep_pipe").unwrap() as u32);
    let inst_hover = ws
        .hover(top_file, inst_offset)
        .expect("expected hover on HLS module instantiation");
    let detail = inst_hover
        .declaration
        .and_then(|d| d.detail)
        .expect("expected schedule detail on HLS instantiation hover");
    assert!(
        detail.contains("HLS Pipeline Schedule") && detail.contains("Initiation Interval (II): 1"),
        "unexpected instantiation hover detail: {detail}"
    );

    // Au @ 100 MHz vs Cu @ 100 MHz: switching board invalidates the schedule cache and
    // inserts more timing-driven pipeline stages on iCE40 than Artix-7.
    let au_hints = ws.inlay_hints(pipe_file, None);
    let au_reports = ws.hls_reports_for_module("deep_pipe");
    assert_eq!(au_hints.len(), 1);
    let au_stages = au_reports[0].stage_count;

    ws.set_board(Some(Board::Cu));
    let cu_hints = ws.inlay_hints(pipe_file, None);
    let cu_reports = ws.hls_reports_for_module("deep_pipe");
    assert_eq!(cu_hints.len(), 1);
    let cu_stages = cu_reports[0].stage_count;
    assert!(
        cu_stages > au_stages,
        "expected Cu (iCE40) to insert more pipeline stages than Au (Artix-7): cu={cu_stages}, au={au_stages}"
    );
}

#[test]
fn float_hover_signatures_preview_override_errors_and_acf_clock_updates() {
    use std::collections::HashMap;

    // 1. Hover signatures preserve `float32`, `float16`, `bfloat16`, and `mem` on structs,
    //    struct members, and HLS module headers.
    let mut ws = Workspace::new_empty();
    let float_src = r#"global Geo {
    struct vec3 {
        float32 x,
        float16 y,
        bfloat16 z
    }
}

hls module fp_ker (
    float32 mem table[4],
    float16 stream input a,
    bfloat16 output y
) {
    var v<Geo.vec3>
    v.x = table[0] + $to_float(a)
    v.y = a
    v.z = $to_bfloat(v.x)
    y = v.z
}

module top_caller (input clk, input rst) {
    fp_ker u_ker (.clk(clk), .rst(rst))
    always {
        u_ker.start = 0
        u_ker.table_rdata = 0
        u_ker.a = 0
    }
}
"#;
    let fp_file = ws
        .upsert_file("source/fp_ker.luc", float_src, FileRole::Source)
        .unwrap();
    assert_no_errors(&mut ws);

    let struct_off = TextSize::from(float_src.rfind("vec3").unwrap() as u32);
    let struct_decl = ws
        .hover(fp_file, struct_off)
        .and_then(|h| h.declaration)
        .expect("hover on struct vec3 reference");
    assert!(
        struct_decl
            .line
            .contains("struct vec3 { float32 x, float16 y, bfloat16 z }"),
        "expected float types in struct hover signature, got: {}",
        struct_decl.line
    );

    let member_off = TextSize::from(float_src.find("v.x").unwrap() as u32 + 2);
    let member_decl = ws
        .hover(fp_file, member_off)
        .and_then(|h| h.declaration)
        .expect("hover on v.x");
    assert!(
        member_decl.line.contains("float32 x"),
        "expected `float32 x` in member hover signature, got: {}",
        member_decl.line
    );

    let mod_off = TextSize::from(float_src.rfind("fp_ker").unwrap() as u32);
    let mod_decl = ws
        .hover(fp_file, mod_off)
        .and_then(|h| h.declaration)
        .expect("hover on hls module fp_ker reference");
    assert!(
        mod_decl.line.contains("float32 mem table[4]")
            && mod_decl.line.contains("float16 stream input a")
            && mod_decl.line.contains("bfloat16 output y"),
        "expected float and mem types in module hover signature, got: {}",
        mod_decl.line
    );

    // 2. `translate_file_preview` works immediately after `upsert_file` WITHOUT calling
    //    `ws.diagnostics()` first, AND surfaces `check_module` semantic errors when a
    //    parameter override causes an invalid slice or child constraint failure.
    let mut preview_ws = Workspace::new_empty();
    preview_ws.set_board(Some(Board::Cu));
    let _child_file = preview_ws
        .upsert_file(
            "source/child.luc",
            "module child #(W = 8 : W >= 4) (input d[W], output q[W]) {\n    always { q = d }\n}\n",
            FileRole::Source,
        )
        .unwrap();
    let parent_file = preview_ws
        .upsert_file(
            "source/parent.luc",
            "module parent #(WIDTH = 8) (input x[8], output y[WIDTH]) {\n    child u(#W(WIDTH), .d(x[WIDTH-1:0]))\n    always { y = u.q ^ $resize(x[WIDTH-4:0], WIDTH) }\n}\n",
            FileRole::Source,
        )
        .unwrap();

    // Default override-free preview succeeds WITHOUT calling `preview_ws.diagnostics()` first!
    let ok_preview = preview_ws
        .translate_file_preview(parent_file, &HashMap::new())
        .expect("preview should succeed without prior diagnostics()");
    assert!(
        ok_preview.diagnostics.is_empty(),
        "expected clean default preview, got: {:#?}",
        ok_preview.diagnostics
    );
    assert!(ok_preview.modules[0].param_errors.is_empty());
    assert!(!ok_preview.modules[0].text.is_empty());

    // Invalid override `WIDTH = 2` violates child `W >= 4` and slice `WIDTH - 4`: must report error!
    let mut bad_overrides = HashMap::new();
    bad_overrides.insert(
        "parent".to_owned(),
        vec![("WIDTH".to_owned(), "2".to_owned())],
    );
    let bad_preview = preview_ws
        .translate_file_preview(parent_file, &bad_overrides)
        .expect("preview with bad override");
    assert!(
        !bad_preview.modules[0].param_errors.is_empty(),
        "expected override semantic errors in module.param_errors, got empty (SV: {})",
        bad_preview.modules[0].text
    );
    assert!(
        !bad_preview.diagnostics.is_empty(),
        "expected override semantic errors in preview.diagnostics"
    );
    assert!(
        bad_preview.modules[0].text.is_empty(),
        "broken override must not emit invalid SV"
    );

    // 3. Updating `.acf` clock frequency updates `hls_clock_period_ns()` and `translate_file_preview`
    //    immediately without requiring `diagnostics()` to warm `constraint_cache`.
    let mut acf_ws = Workspace::new_empty();
    acf_ws.set_board(Some(Board::Cu));
    let chain_file = acf_ws
        .upsert_file(
            "source/chain.luc",
            r#"hls pipeline chain_pipe (
    input a[16],
    input b[16],
    input c[16],
    input d[16],
    input e[16],
    input f[16],
    output y[16]
) {
    y = a + b + c + d + e + f
}
"#,
            FileRole::Source,
        )
        .unwrap();
    acf_ws
        .upsert_file(
            "constraint/clock.acf",
            "STANDARD(LVCMOS33), SIDE(TOP) {\n    pin clk CLOCK FREQUENCY(10MHz)\n}\n",
            FileRole::Source,
        )
        .unwrap();
    assert!((acf_ws.hls_clock_period_ns().unwrap() - 100.0).abs() < 1e-6);
    let slow_sv = acf_ws
        .translate_file_preview(chain_file, &HashMap::new())
        .unwrap()
        .modules[0]
        .text
        .clone();

    acf_ws
        .upsert_file(
            "constraint/clock.acf",
            "STANDARD(LVCMOS33), SIDE(TOP) {\n    pin clk CLOCK FREQUENCY(250MHz)\n}\n",
            FileRole::Source,
        )
        .unwrap();
    assert!((acf_ws.hls_clock_period_ns().unwrap() - 4.0).abs() < 1e-6);
    let fast_sv = acf_ws
        .translate_file_preview(chain_file, &HashMap::new())
        .unwrap()
        .modules[0]
        .text
        .clone();
    assert_ne!(
        slow_sv, fast_sv,
        "expected 250MHz .acf constraint update to insert pipeline stage registers in preview SV"
    );
}
