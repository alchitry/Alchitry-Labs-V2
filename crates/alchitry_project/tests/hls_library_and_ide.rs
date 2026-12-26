use std::{fs, path::PathBuf, process::Command};

use alchitry_boards::Board;
use alchitry_diagnostics::Severity;
use alchitry_library::{ComponentLibrary, create_project, list_templates};
use alchitry_project::{FileRole, Workspace};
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

fn assert_no_errors(ws: &mut Workspace) {
    let errors: Vec<_> = ws
        .diagnostics()
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "unexpected diagnostics: {errors:#?}");
}

fn simulate_sv(files: &[lucid_sv::SvFile], tb_sv: &str, tag: &str) {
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

    let mut iverilog = Command::new("iverilog");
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

    let run = Command::new("vvp")
        .arg(&sim_out)
        .output()
        .expect("vvp must be available");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && stdout.contains("PASS"),
        "vvp failed for {tag}:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

fn yosys_synth_check(files: &[lucid_sv::SvFile], top: &str, board: Board, tag: &str) {
    let dir = TempDir::new(tag);
    let mut read_cmds = Vec::new();
    for file in files {
        let path = dir.0.join(&file.name);
        fs::write(&path, &file.text).unwrap();
        read_cmds.push(format!("read_verilog -sv {}", path.display()));
    }
    let synth_cmd = match board.family() {
        alchitry_boards::FpgaFamily::Ice40 => format!("synth_ice40 -top {top}"),
        alchitry_boards::FpgaFamily::Artix7 => format!("synth_xilinx -family xc7 -top {top}"),
    };
    let script = format!("{}; {synth_cmd}", read_cmds.join("; "));
    let out = Command::new("yosys")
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

#[test]
fn hls_library_components_and_demo_template_materialize_for_cu_and_au() {
    let library = ComponentLibrary::default();
    let catalog = library.catalog();
    for expected in [
        "HLS/hls_gcd.luc",
        "HLS/hls_dot_product.luc",
        "HLS/hls_fir_filter.luc",
        "HLS/hls_reg_init_sequencer.luc",
    ] {
        let entry = catalog
            .iter()
            .find(|item| item.file == expected)
            .unwrap_or_else(|| panic!("missing built-in HLS component {expected}"));
        assert_eq!(entry.categories, vec!["HLS"]);
        assert!(entry.component.supports_board(Board::Cu));
        assert!(entry.component.supports_board(Board::Au));
    }

    let templates = list_templates().unwrap();
    let hls_demo = templates
        .iter()
        .find(|tpl| tpl.name == "HLS Demo")
        .expect("missing HLS Demo template");
    assert!(hls_demo.compatible_boards.contains(&Board::Cu));
    assert!(hls_demo.compatible_boards.contains(&Board::Au));

    for board in [Board::Cu, Board::Au] {
        let temp = TempDir::new(&format!("demo-{}", board.name().replace(' ', "_")));
        let dest = temp.0.join("HLS Demo");
        let alp_path = create_project(&hls_demo.id, "HLS Demo", board, &dest).unwrap();
        let mut ws = Workspace::new_empty();
        let alp_text = fs::read_to_string(&alp_path).unwrap();
        ws.load_project(&alp_path, &alp_text, &library);
        assert_no_errors(&mut ws);

        let translation = ws.translate();
        assert!(
            translation.diagnostics.is_empty(),
            "translation errors on {board}: {:#?}",
            translation.diagnostics
        );
        yosys_synth_check(
            &translation.files,
            "alchitry_top",
            board,
            &format!("hls-demo-synth-{}", board.name().replace(' ', "_")),
        );
    }
}

#[test]
fn hls_library_reg_init_sequencer_and_kernels_simulate_and_synth_on_cu_and_au() {
    let library = ComponentLibrary::default();

    // 1. Simulate and synthesize `hls_reg_init_sequencer` on both Cu and Au.
    let seq_comp = library.find("HLS/hls_reg_init_sequencer.luc").unwrap();
    for board in [Board::Cu, Board::Au] {
        let mut ws = Workspace::new_empty();
        ws.set_board(Some(board));
        ws.set_top(Some("hls_reg_init_sequencer".to_owned()));
        ws.upsert_file(
            "source/hls_reg_init_sequencer.luc",
            seq_comp.text.clone(),
            FileRole::Source,
        )
        .unwrap();
        assert_no_errors(&mut ws);
        let tr = ws.translate();
        assert!(tr.diagnostics.is_empty(), "{:#?}", tr.diagnostics);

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
        simulate_sv(&tr.files, tb, "reg-init-seq");
        yosys_synth_check(&tr.files, "hls_reg_init_sequencer", board, "reg-init-synth");
    }

    // 2. Verify `hls_dot_product` and `hls_fir_filter` schedule at II = 1 and synthesize cleanly.
    for (comp_path, top_name) in [
        ("HLS/hls_dot_product.luc", "hls_dot_product"),
        ("HLS/hls_fir_filter.luc", "hls_fir_filter"),
    ] {
        let comp = library.find(comp_path).unwrap();
        for board in [Board::Cu, Board::Au] {
            let mut ws = Workspace::new_empty();
            ws.set_board(Some(board));
            ws.set_top(Some(top_name.to_owned()));
            let file_id = ws
                .upsert_file(
                    format!("source/{top_name}.luc"),
                    comp.text.clone(),
                    FileRole::Source,
                )
                .unwrap();
            assert_no_errors(&mut ws);

            let hints = ws.inlay_hints(file_id, None);
            assert!(
                hints.iter().any(|h| h.label.contains("pipelined: II = 1")),
                "expected II=1 inlay hint for {top_name} on {board}, got: {hints:#?}"
            );

            let tr = ws.translate();
            assert!(tr.diagnostics.is_empty(), "{:#?}", tr.diagnostics);
            yosys_synth_check(&tr.files, top_name, board, top_name);
        }
    }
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
