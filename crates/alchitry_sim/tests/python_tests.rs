use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use alchitry_library::ComponentLibrary;
use alchitry_project::{FileRole, Workspace};
use alchitry_sim::{
    PyDriverEvent, SimOptions, Simulator, TestStatus, Trace, run_python_tests,
    run_python_tests_with_cancel, stage,
};
use alchitry_toolchain::{CxxStatus, Platform, Tool, Toolchain};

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
        .join("sim-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn load_io_v2_demo() -> (Workspace, PathBuf) {
    let project_dir =
        workspace_root().join("crates/alchitry_library/library/projects/Lucid/Io V2 Demo");
    let alp_path = project_dir.join("Io V2 Demo.alp");
    let text = fs::read_to_string(&alp_path).unwrap();
    let mut workspace = Workspace::new();
    workspace.load_project(&alp_path, text, &ComponentLibrary::default());
    (workspace, project_dir)
}

#[test]
fn example_python_tests_pass_on_icarus_and_write_fst_with_internal_signals() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let (mut workspace, project_dir) = load_io_v2_demo();
    let out = temp_dir("io v2 demo examples");
    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    let tests = vec![
        project_dir.join("tests/test_counter.py"),
        project_dir.join("tests/test_edge_detector.py"),
        project_dir.join("tests/test_top.py"),
    ];
    let options = SimOptions {
        out_dir: out.join("run"),
        trace: Trace::Fst,
        jobs: 2,
        ..SimOptions::default()
    };

    let reports = run_python_tests(&staged, &tests, &toolchain, &options, &mut workspace);
    assert_eq!(reports.len(), 5, "{reports:#?}");
    for report in &reports {
        assert_eq!(
            report.status,
            TestStatus::Passed,
            "test {} failed: {:?}\n{}\n{}",
            report.name,
            report.message,
            report.traceback.as_deref().unwrap_or(""),
            report.output
        );
    }

    // Parametrize produced one report per case for button = 0, 2, 4.
    for button in [0, 2, 4] {
        let expected = format!("button_lights_led/button={button}");
        assert!(
            reports.iter().any(|report| report.name == expected),
            "missing parametrized report {expected}: {reports:#?}"
        );
    }

    // Verify FST waveform for counter contains internal signal `D_ctr_q`.
    let counter_report = reports
        .iter()
        .find(|report| report.name == "counts_and_wraps")
        .unwrap();
    let wave = counter_report
        .waveform
        .as_ref()
        .expect("counter FST waveform should be written");
    assert!(wave.is_file(), "waveform missing: {}", wave.display());
    let vcd = out.join("counter.vcd");
    let status = toolchain
        .command(Tool::Fst2vcd)
        .arg("-f")
        .arg(wave)
        .arg("-o")
        .arg(&vcd)
        .status()
        .unwrap();
    assert!(status.success(), "fst2vcd failed");
    let vcd_text = fs::read_to_string(&vcd).unwrap();
    assert!(
        vcd_text.contains("D_ctr_q"),
        "expected internal signal D_ctr_q in waveform VCD"
    );

    let _ = fs::remove_dir_all(out);
}

#[test]
fn bit_position_loopback_round_trips_arrays_structs_and_signed_ports() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let out = temp_dir("bit loopback");
    let mut workspace = Workspace::new();
    workspace
        .upsert_file(
            "types.luc",
            r#"global Types {
    struct packet {
        header[8],
        signed payload[2][4]
    }
}
"#,
            FileRole::Source,
        )
        .unwrap();
    workspace
        .upsert_file(
            "loopback.luc",
            r#"module loopback (
    input clk,
    input pkt_in<Types.packet>,
    output pkt_out<Types.packet>,
    input grid_in[3][4],
    output grid_out[3][4],
    signed input sval_in[4],
    signed output sval_out[4]
) {
    always {
        pkt_out = pkt_in
        grid_out = grid_in
        sval_out = sval_in
    }
}
"#,
            FileRole::Source,
        )
        .unwrap();
    workspace.set_top(Some("loopback".to_owned()));
    let staged = stage(&mut workspace, out.join("staged")).unwrap();

    let test_file = out.join("test_loopback.py");
    fs::write(
        &test_file,
        r#"import cocotb
from cocotb.triggers import Timer
import alchitry

@cocotb.test()
async def round_trip_all_fields(dut):
    io = alchitry.lucid(dut)
    io.pkt_in.header.value = 0xCA
    io.pkt_in.payload[0].value = -5
    io.pkt_in.payload[1].value = 6
    io.grid_in[0].value = 0x1
    io.grid_in[1].value = 0xA
    io.grid_in[2].value = 0xF
    io.sval_in.value = -7
    await Timer(5, unit="ns")
    assert int(io.pkt_out.header.value) == 0xCA
    assert int(io.pkt_out.payload[0].value) == -5
    assert int(io.pkt_out.payload[1].value) == 6
    assert int(io.grid_out[0].value) == 0x1
    assert int(io.grid_out[1].value) == 0xA
    assert int(io.grid_out[2].value) == 0xF
    assert int(io.sval_out.value) == -7
    assert io.sval_out.value.to_signed() == -7
"#,
    )
    .unwrap();

    let options = SimOptions {
        out_dir: out.join("run"),
        ..SimOptions::default()
    };
    let reports = run_python_tests(&staged, &[test_file], &toolchain, &options, &mut workspace);
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].status,
        TestStatus::Passed,
        "{:?}\n{}\n{}",
        reports[0].message,
        reports[0].traceback.as_deref().unwrap_or(""),
        reports[0].output
    );
    let _ = fs::remove_dir_all(out);
}

fn stage_pass_workspace(out: &Path) -> (Workspace, alchitry_sim::StagedDesign) {
    let mut workspace = Workspace::new();
    workspace
        .upsert_file(
            "pass.luc",
            "module pass (input clk, input a[4], output b[4]) {\n    always {\n        b = a\n    }\n}\n",
            FileRole::Source,
        )
        .unwrap();
    workspace.set_top(Some("pass".to_owned()));
    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    (workspace, staged)
}

#[test]
fn python_test_assertion_failure_reports_traceback_and_location() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let out = temp_dir("py-assert-fail");
    let (mut workspace, staged) = stage_pass_workspace(&out);

    let fail_file = out.join("test_assert_fail.py");
    fs::write(
        &fail_file,
        r#"import cocotb
from cocotb.triggers import Timer

@cocotb.test()
async def asserts_wrong_value(dut):
    dut.a.value = 3
    await Timer(5, unit="ns")
    assert int(dut.b.value) == 9, "deliberate mismatch"
"#,
    )
    .unwrap();

    let options = SimOptions {
        out_dir: out.join("run"),
        trace: Trace::None,
        ..SimOptions::default()
    };
    let reports = run_python_tests(
        &staged,
        std::slice::from_ref(&fail_file),
        &toolchain,
        &options,
        &mut workspace,
    );

    assert_eq!(reports.len(), 1);
    let failed = &reports[0];
    assert_eq!(failed.name, "asserts_wrong_value");
    assert_eq!(failed.status, TestStatus::Failed, "{failed:#?}");
    assert!(
        failed
            .traceback
            .as_deref()
            .unwrap_or("")
            .contains("deliberate mismatch"),
        "{failed:#?}"
    );
    let (loc_file, loc_line) = failed.location.as_ref().expect("location should be set");
    assert_eq!(loc_file.file_name(), fail_file.file_name());
    assert_eq!(*loc_line, 8);

    let _ = fs::remove_dir_all(out);
}

#[test]
fn python_test_timeout_reports_failed() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let out = temp_dir("py-timeout");
    let (mut workspace, staged) = stage_pass_workspace(&out);

    let timeout_file = out.join("test_timeout.py");
    fs::write(
        &timeout_file,
        r#"import cocotb
from cocotb.triggers import Timer

@cocotb.test(timeout_time=50, timeout_unit="ns")
async def hits_timeout(dut):
    await Timer(1, unit="us")
"#,
    )
    .unwrap();

    let options = SimOptions {
        out_dir: out.join("run"),
        trace: Trace::None,
        ..SimOptions::default()
    };
    let reports = run_python_tests(
        &staged,
        &[timeout_file],
        &toolchain,
        &options,
        &mut workspace,
    );

    assert_eq!(reports.len(), 1);
    let timed_out = &reports[0];
    assert_eq!(timed_out.name, "hits_timeout");
    assert_eq!(timed_out.status, TestStatus::Failed, "{timed_out:#?}");
    assert!(
        timed_out
            .message
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("timeout"),
        "{timed_out:#?}"
    );

    let _ = fs::remove_dir_all(out);
}

#[test]
fn python_test_import_error_reports_errored() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let out = temp_dir("py-import-err");
    let (mut workspace, staged) = stage_pass_workspace(&out);

    let bad_import = out.join("test_bad_import.py");
    fs::write(&bad_import, "raise RuntimeError('boom at import')\n").unwrap();

    let options = SimOptions {
        out_dir: out.join("run"),
        trace: Trace::None,
        ..SimOptions::default()
    };
    let reports = run_python_tests(&staged, &[bad_import], &toolchain, &options, &mut workspace);

    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].name, "<import>");
    assert_eq!(reports[0].status, TestStatus::Errored);
    assert!(
        reports[0]
            .message
            .as_deref()
            .unwrap_or("")
            .contains("boom at import")
    );

    let _ = fs::remove_dir_all(out);
}

#[test]
fn python_test_child_crash_reports_errored() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let out = temp_dir("py-crash");
    let (mut workspace, staged) = stage_pass_workspace(&out);

    let crash_file = out.join("test_crash.py");
    fs::write(
        &crash_file,
        r#"import os
import cocotb

@cocotb.test()
async def aborts_child(dut):
    os._exit(134)
"#,
    )
    .unwrap();

    let options = SimOptions {
        out_dir: out.join("run"),
        trace: Trace::None,
        ..SimOptions::default()
    };
    let reports = run_python_tests(&staged, &[crash_file], &toolchain, &options, &mut workspace);

    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].name, "aborts_child");
    assert_eq!(reports[0].status, TestStatus::Errored, "{reports:#?}");

    let _ = fs::remove_dir_all(out);
}

#[test]
fn cache_hit_skips_rebuild_on_unchanged_rerun() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let (mut workspace, project_dir) = load_io_v2_demo();
    let out = temp_dir("cache hit");
    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    let test_file = project_dir.join("tests/test_counter.py");
    let options = SimOptions {
        out_dir: out.join("run"),
        ..SimOptions::default()
    };

    let cancelled = AtomicBool::new(false);
    let mut first_hits = 0usize;
    let first = run_python_tests_with_cancel(
        &staged,
        std::slice::from_ref(&test_file),
        &toolchain,
        &options,
        &mut workspace,
        &cancelled,
        &mut |event| {
            if matches!(event, PyDriverEvent::CacheHit(_)) {
                first_hits += 1;
            }
        },
    );
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].status, TestStatus::Passed);
    assert_eq!(first_hits, 0);

    let mut second_hits = 0usize;
    let second = run_python_tests_with_cancel(
        &staged,
        std::slice::from_ref(&test_file),
        &toolchain,
        &options,
        &mut workspace,
        &cancelled,
        &mut |event| {
            if matches!(event, PyDriverEvent::CacheHit(_)) {
                second_hits += 1;
            }
        },
    );
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].status, TestStatus::Passed);
    assert_eq!(second_hits, 1, "second run should be a build cache hit");

    let _ = fs::remove_dir_all(out);
}

#[test]
fn python_tests_report_errored_when_verilator_cxx_missing() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let (mut workspace, project_dir) = load_io_v2_demo();
    let out = temp_dir("verilator missing cxx");
    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    let counter_test = project_dir.join("tests/test_counter.py");

    let mut no_cxx_tc = toolchain.clone();
    no_cxx_tc.cxx = CxxStatus::Missing {
        reason: "forced missing compiler for test".to_owned(),
    };
    let options = SimOptions {
        out_dir: out.join("missing"),
        simulator: Some(Simulator::Verilator),
        ..SimOptions::default()
    };
    let missing_reports = run_python_tests(
        &staged,
        std::slice::from_ref(&counter_test),
        &no_cxx_tc,
        &options,
        &mut workspace,
    );
    assert_eq!(missing_reports.len(), 1);
    assert_eq!(missing_reports[0].status, TestStatus::Errored);
    assert!(
        missing_reports[0]
            .message
            .as_deref()
            .unwrap_or("")
            .contains("ALCHITRY_CXX")
            || missing_reports[0]
                .message
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains("windows"),
        "{missing_reports:#?}"
    );

    let _ = fs::remove_dir_all(out);
}

#[test]
fn python_tests_run_with_verilator_cli_override_and_write_fst() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    if toolchain.platform.platform == Platform::WindowsX64
        || !matches!(toolchain.cxx, CxxStatus::Available { .. })
    {
        return;
    }

    let (mut workspace, project_dir) = load_io_v2_demo();
    let out = temp_dir("verilator cli override");
    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    let counter_test = project_dir.join("tests/test_counter.py");

    let cli_opts = SimOptions {
        out_dir: out.join("verilator_cli"),
        simulator: Some(Simulator::Verilator),
        trace: Trace::Fst,
        ..SimOptions::default()
    };
    let reports = run_python_tests(
        &staged,
        std::slice::from_ref(&counter_test),
        &toolchain,
        &cli_opts,
        &mut workspace,
    );
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].status,
        TestStatus::Passed,
        "{:?}\n{}\n{}",
        reports[0].message,
        reports[0].traceback.as_deref().unwrap_or(""),
        reports[0].output
    );
    assert!(
        reports[0]
            .waveform
            .as_ref()
            .is_some_and(|path| Path::new(path).is_file()),
        "verilator FST waveform missing: {reports:#?}"
    );

    let _ = fs::remove_dir_all(out);
}

#[test]
fn python_tests_honor_per_test_verilator_decorator() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    if toolchain.platform.platform == Platform::WindowsX64
        || !matches!(toolchain.cxx, CxxStatus::Available { .. })
    {
        return;
    }

    let (mut workspace, _) = load_io_v2_demo();
    let out = temp_dir("verilator decorator");
    let staged = stage(&mut workspace, out.join("staged")).unwrap();

    let per_test_file = out.join("test_verilator_decorator.py");
    fs::write(
        &per_test_file,
        r#"import cocotb
from cocotb.triggers import ClockCycles, ReadOnly
import alchitry

@alchitry.target("counter", simulator="verilator", SIZE=4, DIV=0)
@cocotb.test()
async def verilator_target_passes(dut):
    alchitry.clock(dut.clk, "100MHz")
    dut.rst.value = 1
    await ClockCycles(dut.clk, 2)
    dut.rst.value = 0
    await ClockCycles(dut.clk, 5)
    await ReadOnly()
    assert int(dut.value.value) == 5
"#,
    )
    .unwrap();
    let default_opts = SimOptions {
        out_dir: out.join("verilator_dec"),
        ..SimOptions::default()
    };
    let dec_reports = run_python_tests(
        &staged,
        &[per_test_file],
        &toolchain,
        &default_opts,
        &mut workspace,
    );
    assert_eq!(dec_reports.len(), 1);
    assert_eq!(
        dec_reports[0].status,
        TestStatus::Passed,
        "{dec_reports:#?}"
    );

    let _ = fs::remove_dir_all(out);
}

#[test]
fn cancellation_terminates_running_simulator_tree() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let out = temp_dir("cancel");
    let mut workspace = Workspace::new();
    workspace
        .upsert_file(
            "slow.luc",
            "module slow (input clk, output q) {\n    dff c(.clk(clk))\n    always {\n        c.d = ~c.q\n        q = c.q\n    }\n}\n",
            FileRole::Source,
        )
        .unwrap();
    workspace.set_top(Some("slow".to_owned()));
    let staged = stage(&mut workspace, out.join("staged")).unwrap();

    let ready_marker = out.join("sim_ready");
    let slow_file = out.join("test_slow.py");
    fs::write(
        &slow_file,
        format!(
            r#"from pathlib import Path
import time
import cocotb
from cocotb.triggers import Timer

@cocotb.test()
async def sleeps_forever(dut):
    Path({marker:?}).write_text("ready", encoding="utf-8")
    for _ in range(100):
        time.sleep(0.2)
        await Timer(10, unit="ns")
"#,
            marker = ready_marker.to_string_lossy()
        ),
    )
    .unwrap();

    let cancelled = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let signal = cancelled.clone();
    let done_flag = done.clone();
    let marker_for_thread = ready_marker.clone();
    let cancel_thread = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done_flag.load(Ordering::Acquire)
            && !marker_for_thread.exists()
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(20));
        }
        let cancelled_at = Instant::now();
        signal.store(true, Ordering::SeqCst);
        cancelled_at
    });
    let options = SimOptions {
        out_dir: out.join("run"),
        trace: Trace::None,
        ..SimOptions::default()
    };
    let reports = run_python_tests_with_cancel(
        &staged,
        &[slow_file],
        &toolchain,
        &options,
        &mut workspace,
        &cancelled,
        &mut |_| {},
    );
    done.store(true, Ordering::Release);
    let cancelled_at = cancel_thread.join().unwrap();

    assert!(
        cancelled_at.elapsed() < Duration::from_secs(10),
        "cancellation took {:?}",
        cancelled_at.elapsed()
    );
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].status, TestStatus::Errored, "{reports:#?}");
    assert!(
        reports[0]
            .message
            .as_deref()
            .unwrap_or("")
            .contains("cancelled"),
        "{reports:#?}"
    );
    let _ = fs::remove_dir_all(out);
}

#[test]
fn embedded_python_package_passes_python_unit_tests() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let package_dir = alchitry_sim::python_package_dir().unwrap();
    for rel in [
        "alchitry/__init__.py",
        "alchitry/lucid.py",
        "alchitry/runner.py",
        "alchitry/py.typed",
    ] {
        assert!(
            package_dir.join(rel).is_file(),
            "missing extracted embedded file {rel} in {}",
            package_dir.display()
        );
    }
    let tests_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("alchitry_python/python/tests");
    let output = alchitry_sim::python_command(&toolchain)
        .unwrap()
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .args(["-m", "unittest", "discover", "-s"])
        .arg(&tests_dir)
        .arg("-v")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "python unit tests failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn python_tests_override_params_on_monomorphized_top_module() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let out = temp_dir("mono top override");
    let mut workspace = Workspace::new();
    workspace
        .upsert_file(
            "mono_top.luc",
            r#"module mono_top #(
    MODE = 0 : MODE == 0 || MODE == 1,
    VAL = 7 : VAL >= 0
) (
    input clk,
    output out[8]
) {
    const OUT_VAL = MODE == 1 ? VAL : 8d0
    always {
        out = OUT_VAL
    }
}
"#,
            FileRole::Source,
        )
        .unwrap();
    workspace.set_top(Some("mono_top".to_owned()));

    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    // Initial staging emits the single default specialization under `mono_top.sv`
    // with no dispatch wrapper because `mono_top` is the sole root.
    assert!(
        staged
            .translation
            .files
            .iter()
            .any(|f| f.name == "mono_top.sv")
    );

    let test_file = out.join("test_mono_top.py");
    fs::write(
        &test_file,
        r#"import cocotb
from cocotb.triggers import Timer
import alchitry

@alchitry.target("mono_top", MODE=1, VAL=42)
@cocotb.test()
async def honors_param_override_on_monomorphized_top(dut):
    await Timer(1, unit="ns")
    assert int(dut.out.value) == 42, f"expected 42, got {int(dut.out.value)}"
"#,
    )
    .unwrap();

    let options = SimOptions {
        out_dir: out.join("run"),
        trace: Trace::None,
        ..SimOptions::default()
    };
    let reports = run_python_tests(&staged, &[test_file], &toolchain, &options, &mut workspace);
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].status,
        TestStatus::Passed,
        "{:?}\n{}\n{}",
        reports[0].message,
        reports[0].traceback.as_deref().unwrap_or(""),
        reports[0].output
    );

    let _ = fs::remove_dir_all(out);
}
