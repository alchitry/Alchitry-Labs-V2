use std::{fs, path::PathBuf};

use alchitry_library::ComponentLibrary;
use alchitry_project::Workspace;
use alchitry_sim::{
    SimOptions, Simulator, TestStatus, Trace, detect_sv_bench_top, run_sv_bench, stage,
    stage_with_benches,
};
use alchitry_toolchain::{CxxStatus, Tool, Toolchain};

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
        .join("sv-bench-tests")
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
fn detects_portless_top_and_rejects_ported_only_file() {
    let ok = detect_sv_bench_top(
        PathBuf::from("counter_tb.sv").as_path(),
        "module helper(input logic a); endmodule\nmodule counter_tb; initial $finish; endmodule\n",
    );
    assert_eq!(ok.as_deref(), Ok("counter_tb"));

    let err = detect_sv_bench_top(
        PathBuf::from("not_a_tb.sv").as_path(),
        "module only_ported(input logic clk); endmodule\n",
    );
    assert!(err.is_err());
}

fn simulators_to_test(toolchain: &Toolchain) -> Vec<Simulator> {
    let mut simulators = vec![Simulator::Icarus];
    if matches!(toolchain.cxx, CxxStatus::Available { .. }) {
        simulators.push(Simulator::Verilator);
    }
    simulators
}

fn assert_sv_bench_passes_with_fst(simulator: Simulator, dir_name: &str) {
    let Some(toolchain) = toolchain() else {
        return;
    };
    if simulator == Simulator::Verilator && !matches!(toolchain.cxx, CxxStatus::Available { .. }) {
        return;
    }

    let (mut workspace, project_dir) = load_io_v2_demo();
    let out = temp_dir(dir_name);
    let bench = project_dir.join("tests/counter_tb.sv");
    let staged = stage_with_benches(
        &mut workspace,
        out.join("staged"),
        std::slice::from_ref(&bench),
    )
    .unwrap();

    let jobs = std::thread::available_parallelism()
        .map(|n| n.get().min(4))
        .unwrap_or(2);
    let opts = SimOptions {
        out_dir: out.join("run"),
        simulator: Some(simulator),
        trace: Trace::Fst,
        jobs,
        ..SimOptions::default()
    };
    let report = run_sv_bench(&staged, &bench, &toolchain, &opts);
    assert_eq!(
        report.status,
        TestStatus::Passed,
        "{:?}\n{}",
        report.message,
        report.output
    );
    assert_eq!(report.name, "counter_tb");
    assert!(report.sim_time_ps > 0);

    let wave = report.waveform.as_ref().expect("FST waveform missing");
    assert!(wave.is_file());
    let vcd = out.join("counter_tb.vcd");
    let status = toolchain
        .command(Tool::Fst2vcd)
        .arg("-f")
        .arg(wave)
        .arg("-o")
        .arg(&vcd)
        .status()
        .unwrap();
    assert!(status.success());
    let vcd_text = fs::read_to_string(&vcd).unwrap();
    assert!(vcd_text.contains("D_ctr_q"));

    let _ = fs::remove_dir_all(out);
}

fn load_minimal_design() -> Workspace {
    let mut workspace = Workspace::new_empty();
    workspace
        .upsert_file(
            "source/dummy.luc",
            "module dummy (input a, output b) {\n    always {\n        b = a\n    }\n}\n",
            alchitry_project::FileRole::Source,
        )
        .unwrap();
    workspace.set_top(Some("dummy".to_owned()));
    workspace
}

fn run_synthetic_sv_bench_on(
    dir_name: &str,
    file_name: &str,
    source: &str,
    simulators: &[Simulator],
    check: impl Fn(Simulator, &alchitry_sim::TestReport),
) {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let mut workspace = load_minimal_design();
    let out = temp_dir(dir_name);
    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    let tb_path = out.join(file_name);
    fs::write(&tb_path, source).unwrap();
    let jobs = std::thread::available_parallelism()
        .map(|n| n.get().min(4))
        .unwrap_or(2);

    for &sim in simulators {
        if sim == Simulator::Verilator && !matches!(toolchain.cxx, CxxStatus::Available { .. }) {
            continue;
        }
        let opts = SimOptions {
            out_dir: out.join(format!("{sim:?}")),
            simulator: Some(sim),
            trace: Trace::None,
            jobs,
            ..SimOptions::default()
        };
        let report = run_sv_bench(&staged, &tb_path, &toolchain, &opts);
        check(sim, &report);
    }

    let _ = fs::remove_dir_all(out);
}

#[test]
fn counter_sv_bench_passes_on_icarus_with_fst_waveform() {
    assert_sv_bench_passes_with_fst(Simulator::Icarus, "counter bench icarus");
}

#[test]
fn counter_sv_bench_passes_on_verilator_with_fst_waveform() {
    assert_sv_bench_passes_with_fst(Simulator::Verilator, "counter bench verilator");
}

#[test]
fn sv_bench_reports_dollar_error_as_failed() {
    run_synthetic_sv_bench_on(
        "sv_bench_dollar_error",
        "err_tb.sv",
        "`timescale 1ns/1ps\nmodule err_tb; initial begin #5; $error(\"explicit error\"); $finish; end endmodule\n",
        &[Simulator::Icarus],
        |sim, report| {
            assert_eq!(report.status, TestStatus::Failed, "{sim:?}: {report:#?}");
            assert!(
                report.output.contains("explicit error"),
                "{sim:?}: {report:#?}"
            );
        },
    );
}

#[test]
fn sv_bench_reports_assertion_failure_as_failed() {
    run_synthetic_sv_bench_on(
        "sv_bench_assert",
        "assert_tb.sv",
        "`timescale 1ns/1ps\nmodule assert_tb; initial begin #5; assert (1 == 0) else $error(\"bad assert\"); $finish; end endmodule\n",
        &[Simulator::Icarus],
        |sim, report| {
            assert_eq!(report.status, TestStatus::Failed, "{sim:?}: {report:#?}");
            assert!(report.output.contains("bad assert"), "{sim:?}: {report:#?}");
        },
    );
}

#[test]
fn sv_bench_reports_dollar_fatal_as_failed() {
    run_synthetic_sv_bench_on(
        "sv_bench_fatal",
        "fatal_tb.sv",
        "`timescale 1ns/1ps\nmodule fatal_tb; initial begin #5; $fatal(1, \"fatal stop\"); end endmodule\n",
        &[Simulator::Icarus],
        |sim, report| {
            assert_eq!(report.status, TestStatus::Failed, "{sim:?}: {report:#?}");
            assert!(report.output.contains("fatal stop"), "{sim:?}: {report:#?}");
        },
    );
}

#[test]
fn sv_bench_reports_missing_finish_as_failed() {
    run_synthetic_sv_bench_on(
        "sv_bench_missing_finish",
        "no_finish_tb.sv",
        "`timescale 1ns/1ps\nmodule no_finish_tb; initial begin #5; $display(\"forgot finish\"); end endmodule\n",
        &[Simulator::Icarus],
        |sim, report| {
            assert_eq!(report.status, TestStatus::Failed, "{sim:?}: {report:#?}");
            assert!(
                report.message.as_deref().unwrap_or("").contains("$finish"),
                "{sim:?}: {report:#?}"
            );
        },
    );
}

#[test]
fn sv_bench_reports_compile_error_as_errored() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let sims = simulators_to_test(&toolchain);
    run_synthetic_sv_bench_on(
        "sv_bench_compile_error",
        "compile_err_tb.sv",
        "module compile_err_tb; assign = ???; endmodule\n",
        &sims,
        |sim, report| {
            assert_eq!(report.status, TestStatus::Errored, "{sim:?}: {report:#?}");
        },
    );
}

#[test]
fn sv_bench_verilator_missing_cxx_reports_errored() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let (mut workspace, _) = load_io_v2_demo();
    let out = temp_dir("sv_bench_missing_cxx");
    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    let err_tb = out.join("err_tb.sv");
    fs::write(
        &err_tb,
        "`timescale 1ns/1ps\nmodule err_tb; initial begin #5; $finish; end endmodule\n",
    )
    .unwrap();

    let mut no_cxx = toolchain.clone();
    no_cxx.cxx = CxxStatus::Missing {
        reason: "forced missing compiler".to_owned(),
    };
    let v_opts = SimOptions {
        out_dir: out.join("missing_cxx"),
        simulator: Some(Simulator::Verilator),
        trace: Trace::None,
        ..SimOptions::default()
    };
    let report = run_sv_bench(&staged, &err_tb, &no_cxx, &v_opts);
    assert_eq!(report.status, TestStatus::Errored);
    assert!(
        report
            .message
            .as_deref()
            .unwrap_or("")
            .contains("ALCHITRY_CXX")
    );

    let _ = fs::remove_dir_all(out);
}
