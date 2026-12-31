use std::{collections::BTreeMap, fs, path::PathBuf, time::Duration};

use alchitry_boards::Board;
use alchitry_diagnostics::{FileId, Severity};
use alchitry_library::ComponentLibrary;
use alchitry_project::{FileRole, SvSource, Workspace, extract_sv_waveform_index};
use alchitry_sim::{
    BoardBinding, InteractiveSim, Layout, ManifestBuilder, PortShape, ScopeStyle, SignalRole,
    SimCommand, SimOptions, Simulator, TestKind, TestRef, TestStatus, Trace, ValueRadix,
    WaveformLoadOptions, generate_harness_sv, infer_sv_bench_dut, load_waveform, run_project_tests,
    run_python_tests, stage, stage_with_benches,
};
use alchitry_toolchain::CxxStatus;

use crate::{temp_dir, toolchain};

fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if predicate() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    predicate()
}

/// Python cocotb targeting parameterized & packed-struct SV DUTs:
/// - Unconditionally validates staging, NameMap (`sv_modules`), real `@alchitry.target` +
///   `@cocotb.test()` static checking of SV internal signals & child instances (zero `PY0007`
///   false positives AND verifies an invalid attribute triggers `PY0007`), and package ordering.
/// - When the simulator toolchain is available, also verifies `ManifestBuilder` elaboration with
///   parameter overrides & packed struct layouts plus real `run_python_tests` execution on Icarus.
#[test]
fn python_cocotb_supports_parameterized_and_packed_struct_sv_duts() {
    let pkg_src = r#"package pkt_pkg;
    typedef struct packed {
        logic [3:0] tag;
        logic [3:0] data;
    } pkt_t;
endpackage
"#;
    let sub_src = r#"module sv_alu #(
    parameter int W = 8
) (
    input  logic [W-1:0] a,
    input  logic [W-1:0] b,
    output logic [W-1:0] sum
);
    assign sum = a + b;
endmodule
"#;
    let dut_src = r#"module sv_pkt_dut #(
    parameter int W = 8
) (
    input  logic                clk,
    input  logic                rst,
    input  logic [W-1:0]        din,
    input  pkt_pkg::pkt_t       pkt_in,
    output logic signed [W-1:0] acc,
    output pkt_pkg::pkt_t       pkt_out
);
    logic [W-1:0] alu_sum;
    sv_alu #(.W(W)) u_alu (
        .a(din),
        .b({{(W-4){1'b0}}, pkt_in.data}),
        .sum(alu_sum)
    );

    always_ff @(posedge clk) begin
        if (rst) begin
            acc <= '0;
            pkt_out <= '0;
        end else begin
            acc <= $signed(alu_sum);
            pkt_out.tag <= pkt_in.tag + 4'd1;
            pkt_out.data <= alu_sum[3:0];
        end
    end
endmodule
"#;
    let py_test = r#"import cocotb
from cocotb.triggers import ClockCycles, ReadOnly
import alchitry


@alchitry.target("sv_pkt_dut", W=12)
@cocotb.test()
async def verifies_sv_pkt_dut(dut):
    alchitry.clock(dut.clk, "100MHz")
    dut.rst.value = 1
    dut.din.value = 0
    dut.pkt_in.value = 0
    await ClockCycles(dut.clk, 2)
    dut.rst.value = 0
    dut.din.value = 10
    # pkt_t is packed {tag[3:0], data[3:0]} -> tag=3, data=5 => 0x35
    dut.pkt_in.value = 0x35
    await ClockCycles(dut.clk, 1)
    await ReadOnly()
    assert int(dut.u_alu.sum.value) == 15
    assert int(dut.alu_sum.value) == 15
    assert int(dut.acc.value) == 15
    assert int(dut.pkt_out.value) == 0x4F
"#;

    let mut ws = Workspace::new_empty();
    ws.upsert_file("source/pkt_pkg.sv", pkg_src, FileRole::Source)
        .unwrap();
    ws.upsert_file("source/sv_alu.sv", sub_src, FileRole::Source)
        .unwrap();
    ws.upsert_file("source/sv_pkt_dut.sv", dut_src, FileRole::Source)
        .unwrap();
    ws.upsert_file("tests/test_sv_pkt_dut.py", py_test, FileRole::Test)
        .unwrap();
    ws.set_top(Some("sv_pkt_dut".to_owned()));

    // Zero errors and zero Python checker warnings (`PY0007`, missing `@cocotb.test()`, etc.).
    let diags = ws.diagnostics();
    let py_or_err: Vec<_> = diags
        .iter()
        .filter(|d| d.severity == Severity::Error || d.code.starts_with("PY"))
        .collect();
    assert!(
        py_or_err.is_empty(),
        "unexpected errors or PY diagnostics: {py_or_err:#?}"
    );

    // Negative check: referencing a nonexistent SV attribute MUST trigger `PY0007`, proving the
    // Python static checker actively validated `dut.alu_sum` and `dut.u_alu` above.
    let mut bad_ws = Workspace::new_empty();
    bad_ws
        .upsert_file("source/pkt_pkg.sv", pkg_src, FileRole::Source)
        .unwrap();
    bad_ws
        .upsert_file("source/sv_alu.sv", sub_src, FileRole::Source)
        .unwrap();
    bad_ws
        .upsert_file("source/sv_pkt_dut.sv", dut_src, FileRole::Source)
        .unwrap();
    let bad_py = format!("{py_test}    _ = dut.does_not_exist.value\n");
    bad_ws
        .upsert_file("tests/test_bad.py", &bad_py, FileRole::Test)
        .unwrap();
    bad_ws.set_top(Some("sv_pkt_dut".to_owned()));
    assert!(
        bad_ws.diagnostics().iter().any(|d| d.code == "PY0007"),
        "expected PY0007 for nonexistent SV DUT attribute"
    );

    let out = temp_dir("sv_parity_python_dut");
    let staged = stage(&mut ws, out.join("staged")).expect("stage SV project");

    // Package is ordered ahead of consumer module, and NameMap contains native SV module entries.
    let pkg_pos = staged
        .sources
        .iter()
        .position(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("pkt_pkg.sv"))
        })
        .expect("pkt_pkg.sv staged");
    let dut_pos = staged
        .sources
        .iter()
        .position(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("sv_pkt_dut.sv"))
        })
        .expect("sv_pkt_dut.sv staged");
    assert!(pkg_pos < dut_pos, "package must precede consumer module");

    let dut_map = staged
        .translation
        .name_map
        .sv_modules
        .iter()
        .find(|m| m.sv_module == "sv_pkt_dut")
        .expect("sv_pkt_dut in NameMap::sv_modules");
    assert!(
        dut_map
            .signals
            .iter()
            .any(|s| s.sv_name == "acc" && s.signed),
        "expected signed `acc` in NameMap::sv_modules: {:#?}",
        dut_map.signals
    );

    if let Some(tc) = toolchain() {
        let mut builder = ManifestBuilder::new(&staged, &tc, out.join("manifest_out")).unwrap();
        let params = BTreeMap::from([("W".to_owned(), serde_json::json!(12))]);
        let target = builder
            .target(
                &mut ws,
                "sv_pkt_dut",
                &params,
                Simulator::Icarus,
                vec![TestRef {
                    file: PathBuf::from("tests/test_sv_pkt_dut.py"),
                    module: "test_sv_pkt_dut".to_owned(),
                    name: "verifies_sv_pkt_dut".to_owned(),
                }],
            )
            .expect("elaborate parameterized SV target");
        let din = target.ports.iter().find(|p| p.lucid_name == "din").unwrap();
        assert_eq!(din.bits, 12);
        let acc = target.ports.iter().find(|p| p.lucid_name == "acc").unwrap();
        assert_eq!(acc.bits, 12);
        assert!(acc.signed);
        let pkt_in = target
            .ports
            .iter()
            .find(|p| p.lucid_name == "pkt_in")
            .unwrap();
        assert_eq!(pkt_in.bits, 8);
        assert!(matches!(pkt_in.layout, Layout::Struct { .. }));

        let py_path = out.join("test_sv_pkt_dut.py");
        fs::write(&py_path, py_test).unwrap();
        let options = SimOptions {
            out_dir: out.join("py_run"),
            simulator: Some(Simulator::Icarus),
            trace: Trace::Fst,
            jobs: 2,
            ..SimOptions::default()
        };
        let reports = run_python_tests(&staged, &[py_path], &tc, &options, &mut ws);
        assert_eq!(reports.len(), 1, "{reports:#?}");
        assert_eq!(
            reports[0].status,
            TestStatus::Passed,
            "SV Python test failed: {:?}\n{}\n{}",
            reports[0].message,
            reports[0].traceback.as_deref().unwrap_or(""),
            reports[0].output
        );
    }

    let _ = fs::remove_dir_all(out);
}

/// Interactive Board Simulation with SV tops (plain, parameterized, 2D/unpacked, non-0-based):
/// - Unconditionally validates `BoardBinding::from_project`, `stage`, and `generate_harness_sv`
///   across all 4 SV top styles.
/// - When the simulator toolchain is available, runs live `InteractiveSim` stepping + virtual UART
///   loopback across all 4 SV top styles.
#[test]
fn interactive_board_sim_supports_plain_parameterized_unpacked_and_non_zero_based_sv_tops() {
    let library = ComponentLibrary::default();
    let alchitry_acf = library.find("Constraints/alchitry.acf").unwrap();
    let io_v2_acf = library.find("Constraints/io_v2.acf").unwrap();
    let non_zero_acf = r#"STANDARD(LVCMOS33), SIDE(TOP) {
    pin clk CLOCK FREQUENCY(100MHz)
    UNTIMED {
        pin rst_n RESET
        pin led[8] LED0
        pin led[9] LED1
        pin led[10] LED2
        pin led[11] LED3
        pin led[12] LED4
        pin led[13] LED5
        pin led[14] LED6
        pin led[15] LED7
        pin usb_rx USB_RX
        pin usb_tx USB_TX
    }
}
"#;

    let cases: &[(&str, &str, Option<&str>, bool)] = &[
        (
            "plain_sv",
            r#"module alchitry_top (
    input  logic       clk,
    input  logic       rst_n,
    output logic [7:0] led,
    input  logic       usb_rx,
    output logic       usb_tx
);
    logic [7:0] cnt;
    always_ff @(posedge clk) begin
        if (!rst_n) cnt <= 8'd0;
        else        cnt <= cnt + 8'd1;
    end
    assign led = cnt;
    assign usb_tx = usb_rx;
endmodule
"#,
            None,
            false,
        ),
        (
            "parameterized_sv",
            r#"module alchitry_top #(
    parameter int LED_W = 8
) (
    input  logic             clk,
    input  logic             rst_n,
    output logic [LED_W-1:0] led,
    input  logic             usb_rx,
    output logic             usb_tx
);
    assign led = {LED_W{rst_n}};
    assign usb_tx = usb_rx;
endmodule
"#,
            None,
            false,
        ),
        (
            "unpacked_2d_io_v2_sv",
            r#"module alchitry_top (
    input  logic       clk,
    input  logic       rst_n,
    output logic [7:0] led,
    input  logic       usb_rx,
    output logic       usb_tx,
    output logic [7:0] io_led [0:2],
    output logic [7:0] io_segment,
    output logic [3:0] io_select,
    input  logic [4:0] io_button,
    input  logic [7:0] io_dip [0:2]
);
    assign led = io_dip[0];
    assign io_led[0] = io_dip[0];
    assign io_led[1] = io_dip[1];
    assign io_led[2] = {3'b0, io_button};
    assign io_segment = 8'hFF;
    assign io_select = 4'hF;
    assign usb_tx = usb_rx;
endmodule
"#,
            None,
            true,
        ),
        (
            "non_zero_based_sv",
            r#"module alchitry_top (
    input  logic        clk,
    input  logic        rst_n,
    output logic [15:8] led,
    input  logic        usb_rx,
    output logic        usb_tx
);
    assign led = {8{rst_n}};
    assign usb_tx = usb_rx;
endmodule
"#,
            Some(non_zero_acf),
            false,
        ),
    ];

    let out = temp_dir("sv_parity_interactive");
    for &(case_name, top_src, custom_acf, with_io_v2) in cases {
        let mut ws = Workspace::new();
        ws.set_board(Some(Board::AuV2T35));
        ws.upsert_file("source/alchitry_top.sv", top_src, FileRole::Source)
            .unwrap();
        if let Some(acf_text) = custom_acf {
            ws.upsert_file("constraint/custom.acf", acf_text, FileRole::Source)
                .unwrap();
        } else {
            ws.upsert_file("alchitry.acf", alchitry_acf.text.clone(), FileRole::Library)
                .unwrap();
        }
        if with_io_v2 {
            ws.upsert_file("io_v2.acf", io_v2_acf.text.clone(), FileRole::Library)
                .unwrap();
        }
        ws.set_top(Some("alchitry_top".to_owned()));

        let binding = BoardBinding::from_project(&mut ws)
            .unwrap_or_else(|e| panic!("BoardBinding failed for {case_name}: {e}"));
        let staged = stage(&mut ws, out.join(case_name).join("staged"))
            .unwrap_or_else(|e| panic!("stage failed for {case_name}: {e}"));
        let (harness, _inputs) = generate_harness_sv(&binding);
        assert!(
            harness.contains("alchitry_top dut"),
            "harness for {case_name} missing DUT instantiation:\n{harness}"
        );
        if with_io_v2 {
            assert!(
                binding.io.is_some(),
                "expected Io V2 binding for {case_name}"
            );
        }

        if let Some(tc) = toolchain() {
            let mut sims = vec![Simulator::Icarus];
            if case_name == "plain_sv" && matches!(tc.cxx, CxxStatus::Available { .. }) {
                sims.push(Simulator::Verilator);
            }
            for sim in sims {
                let interactive = InteractiveSim::start(&staged, binding.clone(), &tc, sim, 10_000)
                    .unwrap_or_else(|e| {
                        panic!("InteractiveSim failed for {case_name}/{sim:?}: {e}")
                    });
                interactive.send(SimCommand::Pause);
                interactive.send(SimCommand::SetUartCyclesPerBit(10));
                interactive.send(SimCommand::Reset(true));
                interactive.send(SimCommand::Step(2));
                interactive.send(SimCommand::Reset(false));
                interactive.send(SimCommand::SendUart(b"SV".to_vec()));
                interactive.send(SimCommand::Step(500));
                assert!(
                    wait_until(Duration::from_secs(5), || {
                        interactive.snapshot().uart_rx_bytes == b"SV"
                    }),
                    "expected UART echo 'SV' for {case_name} on {sim:?}, got {:?}",
                    interactive.snapshot().uart_rx_bytes
                );
            }
        }
    }

    let _ = fs::remove_dir_all(out);
}

/// SV testbench runner parity:
/// - Unconditionally verifies DUT inference (`infer_sv_bench_dut`) and staging with benches.
/// - When the simulator toolchain is available, runs multiple SV benches concurrently (`jobs: 2`),
///   verifies silent `$finish(0)` pass, user `$dumpfile`/`$dumpvars` conflict avoidance (isolated
///   per bench build directory), inferred DUT `TestReport.ports`, `.built` stamp cache reuse on
///   repeat run, and failure `location` + `traceback` reporting.
#[test]
fn sv_testbench_runner_supports_dut_inference_parallel_runs_caching_finish_zero_and_failure_locations()
 {
    let dut_src = r#"module signed_adder (
    input  logic              clk,
    input  logic signed [7:0] a,
    input  logic signed [7:0] b,
    output logic signed [8:0] sum
);
    always_ff @(posedge clk) begin
        sum <= a + b;
    end
endmodule
"#;
    let tb_silent_finish = r#"`timescale 1ns/1ps
module tb_silent_finish;
    logic clk = 0;
    logic signed [7:0] a = -8'sd4;
    logic signed [7:0] b = 8'sd7;
    logic signed [8:0] sum;
    always #5 clk = ~clk;

    signed_adder dut (.clk(clk), .a(a), .b(b), .sum(sum));

    initial begin
        @(posedge clk);
        #1;
        if (sum !== 9'sd3) begin
            $error("sum mismatch: got %0d", sum);
        end
        $finish(0);
    end
endmodule
"#;
    let tb_custom_dump = r#"`timescale 1ns/1ps
module tb_custom_dump;
    logic clk = 0;
    logic signed [7:0] a = 8'sd10;
    logic signed [7:0] b = -8'sd15;
    logic signed [8:0] sum;
    always #5 clk = ~clk;

    signed_adder u_dut (.clk(clk), .a(a), .b(b), .sum(sum));

    initial begin
        $dumpfile("custom_user.vcd");
        $dumpvars(0, tb_custom_dump);
        @(posedge clk);
        #1;
        if (sum !== -9'sd5) begin
            $error("expected -5, got %0d", sum);
        end
        $display("PASS");
        $finish;
    end
endmodule
"#;
    let tb_failing = r#"`timescale 1ns/1ps
module tb_failing;
    logic clk = 0;
    logic signed [7:0] a = 8'sd1;
    logic signed [7:0] b = 8'sd2;
    logic signed [8:0] sum;
    always #5 clk = ~clk;

    signed_adder dut (.clk(clk), .a(a), .b(b), .sum(sum));

    initial begin
        @(posedge clk);
        #1;
        $error("intentional parity failure");
        $finish;
    end
endmodule
"#;

    let out = temp_dir("sv_parity_benches");
    let tb1_path = out.join("tb_silent_finish.sv");
    let tb2_path = out.join("tb_custom_dump.sv");
    let tb_fail_path = out.join("tb_failing.sv");
    fs::write(&tb1_path, tb_silent_finish).unwrap();
    fs::write(&tb2_path, tb_custom_dump).unwrap();
    fs::write(&tb_fail_path, tb_failing).unwrap();

    let mut ws = Workspace::new_empty();
    ws.upsert_file("source/signed_adder.sv", dut_src, FileRole::Source)
        .unwrap();
    ws.set_top(Some("signed_adder".to_owned()));

    let staged = stage_with_benches(
        &mut ws,
        out.join("staged"),
        &[tb1_path.clone(), tb2_path.clone()],
    )
    .expect("stage with benches");
    assert!(!staged.sources.is_empty());

    let known_modules = std::collections::HashSet::from(["signed_adder".to_owned()]);
    // Unconditional DUT inference check.
    assert_eq!(
        infer_sv_bench_dut(
            &tb1_path,
            tb_silent_finish,
            "tb_silent_finish",
            &known_modules
        )
        .as_deref(),
        Some("signed_adder")
    );
    assert_eq!(
        infer_sv_bench_dut(&tb2_path, tb_custom_dump, "tb_custom_dump", &known_modules).as_deref(),
        Some("signed_adder")
    );

    if let Some(tc) = toolchain() {
        let run_dir = out.join("parallel_run");
        let benches = vec![tb1_path.clone(), tb2_path.clone()];
        let opts = SimOptions {
            out_dir: run_dir.clone(),
            simulator: Some(Simulator::Icarus),
            trace: Trace::Fst,
            jobs: 2,
            ..SimOptions::default()
        };
        let summary1 = run_project_tests(&mut ws, &run_dir, &[], &benches, &tc, &opts, &mut |_| {})
            .expect("parallel run 1");
        assert!(summary1.success(), "parallel run 1 failed: {summary1:#?}");
        assert_eq!(summary1.reports.len(), 2);
        for rep in &summary1.reports {
            assert_eq!(rep.kind, TestKind::SystemVerilog);
            assert_eq!(rep.status, TestStatus::Passed);
            assert!(
                rep.ports.iter().any(|p| p.lucid_name == "sum" && p.signed),
                "expected inferred signed DUT port `sum` on TestReport.ports: {:#?}",
                rep.ports
            );
            let wave_path = rep
                .waveform
                .as_ref()
                .filter(|w| w.is_file())
                .unwrap_or_else(|| panic!("expected waveform file for {}", rep.name));
            load_waveform(
                wave_path,
                &WaveformLoadOptions {
                    style: ScopeStyle::Testbench,
                    target_module: Some(&rep.name),
                    ports: &rep.ports,
                    name_map: None,
                    sim_time_ps_hint: rep.sim_time_ps,
                },
            )
            .unwrap_or_else(|e| {
                panic!(
                    "expected valid waveform for {} at {}: {e}",
                    rep.name,
                    wave_path.display()
                )
            });
        }

        // Second run reuses `.built` stamp cache cleanly without recompiling the `.vvp`.
        let icarus_root = run_dir.join("sv_bench").join("icarus");
        let build_dir = fs::read_dir(&icarus_root)
            .expect("icarus sv_bench dir")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.is_dir()
                    && path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("tb_silent_finish_"))
            })
            .expect("tb_silent_finish build dir");
        let stamp_path = build_dir.join(".built");
        let vvp_path = build_dir.join("tb_silent_finish.vvp");
        let stamp1 = fs::read_to_string(&stamp_path).expect("build stamp written");
        let vvp_mtime1 = fs::metadata(&vvp_path).expect("vvp built").modified().ok();
        let summary2 = run_project_tests(&mut ws, &run_dir, &[], &benches, &tc, &opts, &mut |_| {})
            .expect("cached run 2");
        assert!(summary2.success(), "cached run 2 failed: {summary2:#?}");
        assert_eq!(fs::read_to_string(&stamp_path).unwrap(), stamp1);
        assert_eq!(
            fs::metadata(&vvp_path).expect("vvp exists").modified().ok(),
            vvp_mtime1,
            "expected cached SV bench run to reuse compiled .vvp without rebuilding"
        );

        // Failing bench populates `location` (file + line) and `traceback`.
        let fail_dir = out.join("fail_run");
        let fail_opts = SimOptions {
            out_dir: fail_dir.clone(),
            simulator: Some(Simulator::Icarus),
            trace: Trace::None,
            jobs: 1,
            ..SimOptions::default()
        };
        let fail_summary = run_project_tests(
            &mut ws,
            &fail_dir,
            &[],
            std::slice::from_ref(&tb_fail_path),
            &tc,
            &fail_opts,
            &mut |_| {},
        )
        .expect("fail run");
        assert!(!fail_summary.success());
        let fail_rep = &fail_summary.reports[0];
        assert_eq!(fail_rep.status, TestStatus::Failed);
        let (loc_path, loc_line) = fail_rep
            .location
            .as_ref()
            .expect("expected parsed failure location on SV bench");
        assert!(
            loc_path.ends_with("tb_failing.sv"),
            "unexpected location path: {}",
            loc_path.display()
        );
        assert!(*loc_line >= 12 && *loc_line <= 16, "line={loc_line}");
        assert!(fail_rep.traceback.is_some());
    }

    let _ = fs::remove_dir_all(out);
}

/// Waveform analysis of one-hot SV enums, `localparam` FSMs, `pkg::enum_t`, signed SV signals,
/// and SV testbench DUT `Ports`/`Internal` grouping (runs unconditionally without external tools).
#[test]
fn waveform_loading_and_ast_analysis_handle_sv_enums_localparam_fsms_signed_and_dut_grouping() {
    let pkg_src = r#"package bus_pkg;
    typedef enum logic [3:0] {
        ST_IDLE = 4'b0001 << 0,
        ST_ADDR = 4'b0001 << 1,
        ST_DATA = 4'b0001 << 2
    } bus_state_t;
endpackage
"#;
    let dut_src = r#"module bus_ctrl (
    input  logic              clk,
    input  logic signed [7:0] offset_in,
    output logic [3:0]        status_out
);
    bus_pkg::bus_state_t bus_state;

    localparam logic [1:0] LP_STOP = 2'd0;
    localparam logic [1:0] LP_GO   = 2'd1;
    logic [1:0] mode_fsm;
    logic signed [7:0] acc_signed;

    always_ff @(posedge clk) begin
        case (mode_fsm)
            LP_STOP: mode_fsm <= LP_GO;
            default: mode_fsm <= LP_STOP;
        endcase
        acc_signed <= acc_signed + offset_in;
    end
    assign status_out = bus_state;
endmodule
"#;

    // 1. AST + CTFE extraction via `extract_sv_waveform_index`.
    let indexed = extract_sv_waveform_index(
        &[
            SvSource {
                file: FileId(1),
                path: PathBuf::from("source/bus_pkg.sv"),
                text: pkg_src.to_owned(),
            },
            SvSource {
                file: FileId(2),
                path: PathBuf::from("source/bus_ctrl.sv"),
                text: dut_src.to_owned(),
            },
        ],
        &[],
        &[],
        &[],
    );
    let ctrl = indexed
        .iter()
        .find(|m| m.name == "bus_ctrl")
        .expect("bus_ctrl indexed");
    let bus_fsm = ctrl
        .fsm_signals
        .iter()
        .find(|(sig, _)| sig == "bus_state")
        .map(|(_, e)| e)
        .expect("bus_state one-hot pkg enum");
    assert_eq!(
        bus_fsm.states,
        vec![
            (1, "ST_IDLE".to_owned()),
            (2, "ST_ADDR".to_owned()),
            (4, "ST_DATA".to_owned()),
        ]
    );
    let lp_fsm = ctrl
        .fsm_signals
        .iter()
        .find(|(sig, _)| sig == "mode_fsm")
        .map(|(_, e)| e)
        .expect("mode_fsm localparam FSM");
    assert_eq!(
        lp_fsm.states,
        vec![(0, "LP_STOP".to_owned()), (1, "LP_GO".to_owned())]
    );
    assert!(ctrl.signed_signals.iter().any(|s| s == "offset_in"));
    assert!(ctrl.signed_signals.iter().any(|s| s == "acc_signed"));
    assert!(!ctrl.signed_signals.iter().any(|s| s == "status_out"));

    // 2. Stage to obtain real `NameMap` with `sv_modules`, then load a matching SV testbench VCD.
    let mut ws = Workspace::new_empty();
    ws.upsert_file("source/bus_pkg.sv", pkg_src, FileRole::Source)
        .unwrap();
    ws.upsert_file("source/bus_ctrl.sv", dut_src, FileRole::Source)
        .unwrap();
    ws.set_top(Some("bus_ctrl".to_owned()));

    let out = temp_dir("sv_parity_waveform");
    let staged = stage(&mut ws, out.join("staged")).expect("stage bus_ctrl");
    let name_map = &staged.translation.name_map;

    let vcd_path = out.join("tb_bus_ctrl.vcd");
    fs::write(
        &vcd_path,
        r#"$timescale 1ns $end
$scope module alchitry_sv_dump $end
$scope module tb_bus_ctrl $end
$var integer 32 ! cycle_cnt $end
$scope module u_dut $end
$var wire 1 " clk $end
$var wire 8 # offset_in [7:0] $end
$var wire 4 $ status_out [3:0] $end
$var reg 8 % acc_signed [7:0] $end
$var reg 4 & bus_state [3:0] $end
$upscope $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
b0 !
0"
b11111100 #
b0001 $
b11111100 %
b0001 &
#10
b1 !
1"
b0010 $
b11111000 %
b0010 &
"#,
    )
    .unwrap();

    let dut_ports = vec![
        PortShape {
            lucid_name: "clk".to_owned(),
            sv_name: "clk".to_owned(),
            direction: "input".to_owned(),
            bits: 1,
            signed: false,
            layout: Layout::Bits,
        },
        PortShape {
            lucid_name: "offset_in".to_owned(),
            sv_name: "offset_in".to_owned(),
            direction: "input".to_owned(),
            bits: 8,
            signed: true,
            layout: Layout::Bits,
        },
        PortShape {
            lucid_name: "status_out".to_owned(),
            sv_name: "status_out".to_owned(),
            direction: "output".to_owned(),
            bits: 4,
            signed: false,
            layout: Layout::Bits,
        },
    ];
    let wave = load_waveform(
        &vcd_path,
        &WaveformLoadOptions {
            style: ScopeStyle::Testbench,
            target_module: Some("tb_bus_ctrl"),
            ports: &dut_ports,
            name_map: Some(name_map),
            sim_time_ps_hint: 0,
        },
    )
    .expect("load SV testbench waveform");

    let dut_group = wave
        .groups
        .iter()
        .find(|g| g.id == "sub/u_dut")
        .expect("u_dut group");
    assert!(dut_group.default_expanded);

    let ports_sub = dut_group
        .subgroups
        .iter()
        .find(|g| g.id == "sub/u_dut/ports")
        .expect("Ports subgroup");
    assert!(ports_sub.default_expanded);
    let offset_sig = ports_sub
        .signals
        .iter()
        .find(|s| s.name == "offset_in")
        .unwrap();
    assert_eq!(offset_sig.role, SignalRole::Input);
    assert!(offset_sig.signed);
    assert_eq!(offset_sig.default_radix, ValueRadix::SignedDec);

    let internal_sub = dut_group
        .subgroups
        .iter()
        .find(|g| g.id == "sub/u_dut/internal")
        .expect("Internal subgroup");
    assert!(!internal_sub.default_expanded);
    let acc_sig = internal_sub
        .signals
        .iter()
        .find(|s| s.name == "acc_signed")
        .unwrap();
    assert!(acc_sig.signed);
    assert_eq!(acc_sig.default_radix, ValueRadix::SignedDec);

    let _ = fs::remove_dir_all(out);
}
