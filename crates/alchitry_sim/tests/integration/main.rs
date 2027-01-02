mod dbg_common;
mod dbg_matrix;
mod dbg_regressions;
mod dbg_transports_and_throughput;
mod hls_waveform_ergonomics;
mod interactive;
mod manifest;
mod python_tests;
mod sv_bench;
mod sv_parity;

use std::{
    fs,
    path::{Path, PathBuf},
};

use alchitry_sim::{SimOptions, Simulator, StagedDesign, TestStatus, Trace, run_sv_bench};
use alchitry_toolchain::{Tool, Toolchain};

pub(crate) fn toolchain() -> Option<Toolchain> {
    match Toolchain::locate() {
        Ok(toolchain) => Some(toolchain),
        Err(error) if std::env::var_os("ALCHITRY_REQUIRE_TOOLCHAIN").is_some() => {
            panic!("required toolchain is missing: {}", error.hint)
        }
        Err(_) => None,
    }
}

pub(crate) fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

pub(crate) fn temp_dir(name: &str) -> PathBuf {
    let dir = workspace_root()
        .join("target")
        .join("debugger-sim-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

const VERILATOR_LINT_FLAGS: &[&str] = &[
    "--lint-only",
    "--timing",
    "-Wno-WIDTHEXPAND",
    "-Wno-WIDTHTRUNC",
    "-Wno-UNUSEDSIGNAL",
    "-Wno-UNUSEDPARAM",
    "-Wno-BLKSEQ",
    "-Wno-UNOPTFLAT",
    "-Wno-TIMESCALEMOD",
    "-Wno-CASEINCOMPLETE",
    "-Wno-CMPCONST",
    "-Wno-ALWCOMBORDER",
    "-Wno-LATCH",
];

/// Runs a debugger RTL testbench on Icarus Verilog for full bit-exact simulation
/// and runs `verilator --lint-only` to verify Verilator compatibility without
/// paying for a slow C++ compilation on every debugger RTL bench (Verilator
/// binary execution is covered directly by `sv_bench`, `python_tests`, and
/// `interactive`).
pub(crate) fn run_debugger_bench(
    out: &Path,
    staged: &StagedDesign,
    tb_path: &Path,
    top_tb: &str,
    pass_banner: &str,
) {
    if let Some(toolchain) = toolchain() {
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let opts = SimOptions {
                    out_dir: out.join("Icarus"),
                    simulator: Some(Simulator::Icarus),
                    trace: Trace::None,
                    jobs: 2,
                    ..SimOptions::default()
                };
                let report = run_sv_bench(staged, tb_path, &toolchain, &opts);
                assert_eq!(
                    report.status,
                    TestStatus::Passed,
                    "Simulator Icarus failed: {:?}\n{}",
                    report.message,
                    report.output
                );
                assert!(
                    report.output.contains(pass_banner),
                    "Missing pass marker on Icarus:\n{}",
                    report.output
                );
            });

            scope.spawn(|| {
                let mut lint_cmd = toolchain.command(Tool::Verilator);
                lint_cmd
                    .args(VERILATOR_LINT_FLAGS)
                    .args(["--top-module", top_tb]);
                for include in &staged.includes {
                    lint_cmd.arg(format!("-I{}", include.display()));
                }
                lint_cmd.args(&staged.sources).arg(tb_path);
                let lint = lint_cmd.output().expect("failed to execute verilator lint");
                assert!(
                    lint.status.success(),
                    "verilator --lint-only failed for {top_tb}:\n{}\n{}",
                    String::from_utf8_lossy(&lint.stdout),
                    String::from_utf8_lossy(&lint.stderr)
                );
            });
        });
    } else {
        let sv_files = &staged.sources;
        if let Ok(iverilog_out) = std::process::Command::new("iverilog")
            .arg("-g2012")
            .arg("-s")
            .arg(top_tb)
            .arg("-o")
            .arg(out.join(format!("{top_tb}.vvp")))
            .args(sv_files)
            .arg(tb_path)
            .output()
        {
            assert!(
                iverilog_out.status.success(),
                "iverilog compile failed:\n{}\n{}",
                String::from_utf8_lossy(&iverilog_out.stdout),
                String::from_utf8_lossy(&iverilog_out.stderr)
            );
            let vvp_out = std::process::Command::new("vvp")
                .arg(out.join(format!("{top_tb}.vvp")))
                .output()
                .expect("failed to execute vvp");
            let stdout = String::from_utf8_lossy(&vvp_out.stdout);
            let stderr = String::from_utf8_lossy(&vvp_out.stderr);
            assert!(
                vvp_out.status.success()
                    && !stdout.contains("ERROR")
                    && !stderr.contains("ERROR")
                    && stdout.contains(pass_banner),
                "iverilog simulation failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }

        if let Ok(lint_out) = std::process::Command::new("verilator")
            .args(VERILATOR_LINT_FLAGS)
            .args(["--top-module", top_tb])
            .args(sv_files)
            .arg(tb_path)
            .output()
        {
            assert!(
                lint_out.status.success(),
                "verilator --lint-only failed for {top_tb}:\n{}\n{}",
                String::from_utf8_lossy(&lint_out.stdout),
                String::from_utf8_lossy(&lint_out.stderr)
            );
        }
    }
}

pub(crate) fn run_fst2vcd(
    toolchain: &Toolchain,
    fst: &Path,
    vcd: &Path,
) -> std::process::ExitStatus {
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mut cmd = toolchain.command(Tool::Fst2vcd);
    cmd.arg("-f").arg(fst).arg("-o").arg(vcd);

    let isolated_tmp = if cfg!(windows) {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("alch-fst2vcd-{}-{seq}", std::process::id()));
        if fs::create_dir_all(&dir).is_ok() {
            cmd.env("TMP", &dir).env("TEMP", &dir);
            Some(dir)
        } else {
            None
        }
    } else {
        None
    };

    let status = cmd.status().unwrap();
    if let Some(dir) = isolated_tmp {
        let _ = fs::remove_dir_all(dir);
    }
    status
}
