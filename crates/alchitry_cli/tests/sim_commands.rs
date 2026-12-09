use std::{fs, path::PathBuf, process::Command};

use alchitry_sim::RunSummary;
use alchitry_toolchain::Toolchain;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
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
fn sim_cli_runs_python_tests_writes_report_and_sets_exit_codes() {
    if !toolchain_available() {
        return;
    }
    let root = workspace_root();
    let out = root
        .join("target")
        .join("sim-cli-tests")
        .join(format!("cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out).unwrap();

    let project_dir = root.join("crates/alchitry_library/library/projects/Lucid/Io V2 Demo");
    let alp = project_dir.join("Io V2 Demo.alp");
    let counter_test = project_dir.join("tests/test_counter.py");
    let report_path = out.join("report.json");

    let output = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .arg("sim")
        .arg(&alp)
        .arg(&counter_test)
        .arg("--out")
        .arg(out.join("run"))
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

    // A failing Python test must exit with status 1.
    let fail_test = out.join("test_cli_fail.py");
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
    let fail_report = out.join("fail_report.json");
    let fail_output = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .arg("sim")
        .arg(&alp)
        .arg(&fail_test)
        .arg("--out")
        .arg(out.join("run_fail"))
        .arg("--report")
        .arg(&fail_report)
        .output()
        .unwrap();
    assert_eq!(fail_output.status.code(), Some(1));
    let fail_summary: RunSummary =
        serde_json::from_slice(&fs::read(&fail_report).unwrap()).unwrap();
    assert_eq!(fail_summary.failed, 1);
    assert!(!fail_summary.success());

    // A project with check errors must be refused before simulation runs.
    let bad_dir = out.join("bad_proj");
    fs::create_dir_all(&bad_dir).unwrap();
    let bad_luc = bad_dir.join("bad.luc");
    fs::write(
        &bad_luc,
        "module bad (input clk) { always { unknown = 1 } }\n",
    )
    .unwrap();
    let bad_output = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .arg("sim")
        .arg(&bad_luc)
        .arg(&fail_test)
        .arg("--out")
        .arg(out.join("run_bad"))
        .output()
        .unwrap();
    assert_eq!(bad_output.status.code(), Some(1));

    // Missing toolchain override prints the install hint and exits 1.
    let no_tc_output = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .arg("sim")
        .arg(&alp)
        .arg(&counter_test)
        .env("ALCHITRY_TOOLCHAIN", out.join("does-not-exist"))
        .output()
        .unwrap();
    assert_eq!(no_tc_output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&no_tc_output.stderr);
    assert!(stderr.contains("ALCHITRY_TOOLCHAIN"), "{stderr}");

    // SV testbench runs through the same `alchitry sim` CLI and JSON report.
    let sv_bench = project_dir.join("tests/counter_tb.sv");
    let sv_report = out.join("sv_report.json");
    let sv_output = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .arg("sim")
        .arg(&alp)
        .arg(&sv_bench)
        .arg("--out")
        .arg(out.join("run_sv"))
        .arg("--report")
        .arg(&sv_report)
        .output()
        .unwrap();
    assert!(
        sv_output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&sv_output.stdout),
        String::from_utf8_lossy(&sv_output.stderr)
    );
    let sv_summary: RunSummary = serde_json::from_slice(&fs::read(&sv_report).unwrap()).unwrap();
    assert_eq!(sv_summary.passed, 1);
    assert!(sv_summary.success());

    let _ = fs::remove_dir_all(out);
}
