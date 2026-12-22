use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

use alchitry_sim::RunSummary;
use alchitry_toolchain::Toolchain;

static DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = workspace_root()
            .join("target")
            .join("sim-cli-tests")
            .join(format!("{name}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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

fn io_v2_demo() -> (PathBuf, PathBuf) {
    let dir = workspace_root().join("crates/alchitry_library/library/projects/Lucid/Io V2 Demo");
    let alp = dir.join("Io V2 Demo.alp");
    (dir, alp)
}

fn toolchain_available() -> bool {
    match Toolchain::locate() {
        Ok(_) => true,
        Err(error) if std::env::var_os("ALCHITRY_REQUIRE_TOOLCHAIN").is_some() => {
            panic!("required toolchain is missing: {}", error.hint)
        }
        Err(_) => false,
    }
}

#[test]
fn sim_cli_missing_toolchain_prints_hint_and_exits_1() {
    let out = TempDir::new("missing-tc");
    let (project_dir, alp) = io_v2_demo();
    let counter_test = project_dir.join("tests/test_counter.py");

    let output = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .arg("sim")
        .arg(&alp)
        .arg(&counter_test)
        .env("ALCHITRY_TOOLCHAIN", out.0.join("does-not-exist"))
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ALCHITRY_TOOLCHAIN"), "{stderr}");
}

#[test]
fn sim_cli_runs_passing_python_test_and_writes_json_report() {
    if !toolchain_available() {
        return;
    }
    let out = TempDir::new("pass-py");
    let (project_dir, alp) = io_v2_demo();
    let counter_test = project_dir.join("tests/test_counter.py");
    let report_path = out.0.join("report.json");

    let output = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .arg("sim")
        .arg(&alp)
        .arg(&counter_test)
        .arg("--out")
        .arg(out.0.join("run"))
        .arg("--report")
        .arg(&report_path)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("PASSED"), "{stdout}");
    assert!(stdout.contains("1 passed, 0 failed, 0 errored"), "{stdout}");

    let summary: RunSummary = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(summary.passed, 1);
    assert_eq!(summary.failed, 0);
    assert_eq!(summary.errored, 0);
    assert!(summary.success());
}

#[test]
fn sim_cli_failing_python_test_exits_with_code_1() {
    if !toolchain_available() {
        return;
    }
    let out = TempDir::new("fail-py");
    let (_, alp) = io_v2_demo();
    let fail_test = out.0.join("test_cli_fail.py");
    fs::write(
        &fail_test,
        r#"import cocotb
from cocotb.triggers import Timer
import alchitry

@alchitry.target("counter", SIZE=4, DIV=0)
@cocotb.test()
async def always_fails(dut):
    await Timer(5, unit="ns")
    assert False, "cli failure check"
"#,
    )
    .unwrap();
    let fail_report = out.0.join("fail_report.json");

    let output = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .arg("sim")
        .arg(&alp)
        .arg(&fail_test)
        .arg("--out")
        .arg(out.0.join("run_fail"))
        .arg("--report")
        .arg(&fail_report)
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let summary: RunSummary = serde_json::from_slice(&fs::read(&fail_report).unwrap()).unwrap();
    assert_eq!(summary.failed, 1);
    assert!(!summary.success());
}

#[test]
fn sim_cli_refuses_project_with_check_errors() {
    if !toolchain_available() {
        return;
    }
    let out = TempDir::new("check-err");
    let bad_luc = out.0.join("bad.luc");
    fs::write(
        &bad_luc,
        "module bad (input clk) { always { unknown = 1 } }\n",
    )
    .unwrap();
    let dummy_test = out.0.join("test_dummy.py");
    fs::write(&dummy_test, "import cocotb\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .arg("sim")
        .arg(&bad_luc)
        .arg(&dummy_test)
        .arg("--out")
        .arg(out.0.join("run_bad"))
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn sim_cli_runs_sv_bench_and_writes_json_report() {
    if !toolchain_available() {
        return;
    }
    let out = TempDir::new("sv-bench");
    let (project_dir, alp) = io_v2_demo();
    let sv_bench = project_dir.join("tests/counter_tb.sv");
    let sv_report = out.0.join("sv_report.json");

    let output = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .arg("sim")
        .arg(&alp)
        .arg(&sv_bench)
        .arg("--out")
        .arg(out.0.join("run_sv"))
        .arg("--report")
        .arg(&sv_report)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let summary: RunSummary = serde_json::from_slice(&fs::read(&sv_report).unwrap()).unwrap();
    assert_eq!(summary.passed, 1);
    assert!(summary.success());
}

#[test]
fn sim_cli_exits_1_when_no_test_files_found() {
    if !toolchain_available() {
        return;
    }
    let out = TempDir::new("no-tests");
    let src_luc = out.0.join("top.luc");
    fs::write(&src_luc, "module top (input clk) { always {} }\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .arg("sim")
        .arg(&src_luc)
        .arg("--top")
        .arg("top")
        .arg("--out")
        .arg(out.0.join("run"))
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no test files found"), "{stderr}");
}

#[test]
fn sim_cli_honors_filter_and_trace_none() {
    if !toolchain_available() {
        return;
    }
    let out = TempDir::new("filter-trace");
    let (project_dir, alp) = io_v2_demo();
    let counter_test = project_dir.join("tests/test_counter.py");
    let edge_test = project_dir.join("tests/test_edge_detector.py");
    let report_path = out.0.join("report.json");

    let output = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .arg("sim")
        .arg(&alp)
        .arg(&counter_test)
        .arg(&edge_test)
        .arg("-k")
        .arg("counts_and_wraps")
        .arg("--trace")
        .arg("none")
        .arg("--out")
        .arg(out.0.join("run"))
        .arg("--report")
        .arg(&report_path)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let summary: RunSummary = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(summary.reports.len(), 1);
    assert_eq!(summary.reports[0].name, "counts_and_wraps");
    assert_eq!(summary.reports[0].waveform, None);
}
