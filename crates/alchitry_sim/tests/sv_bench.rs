use std::{fs, path::PathBuf};

use alchitry_library::ComponentLibrary;
use alchitry_project::Workspace;
use alchitry_sim::{
    SimOptions, Simulator, TestStatus, Trace, detect_sv_bench_top, run_sv_bench, stage,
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

#[test]
fn counter_sv_bench_passes_on_icarus_and_verilator_with_waveforms() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let (mut workspace, project_dir) = load_io_v2_demo();
    let out = temp_dir("counter bench");
    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    let bench = project_dir.join("tests/counter_tb.sv");

    // Default: Icarus with FST waveform.
    let icarus_opts = SimOptions {
        out_dir: out.join("icarus"),
        trace: Trace::Fst,
        ..SimOptions::default()
    };
    let report = run_sv_bench(&staged, &bench, &toolchain, &icarus_opts);
    assert_eq!(
        report.status,
        TestStatus::Passed,
        "{:?}\n{}",
        report.message,
        report.output
    );
    assert_eq!(report.name, "counter_tb");
    assert!(report.sim_time_ps > 0);
    let wave = report.waveform.as_ref().expect("Icarus FST wave missing");
    assert!(wave.is_file());

    // Confirm internal signals exist in the FST waveform.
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

    // Opt-in Verilator when a C++20 compiler is detected (including Windows MSYS2 g++).
    if matches!(toolchain.cxx, CxxStatus::Available { .. }) {
        let verilator_opts = SimOptions {
            out_dir: out.join("verilator"),
            simulator: Some(Simulator::Verilator),
            trace: Trace::Fst,
            jobs: 2,
            ..SimOptions::default()
        };
        let v_report = run_sv_bench(&staged, &bench, &toolchain, &verilator_opts);
        assert_eq!(
            v_report.status,
            TestStatus::Passed,
            "{:?}\n{}",
            v_report.message,
            v_report.output
        );
        let v_wave = v_report
            .waveform
            .as_ref()
            .expect("Verilator FST wave missing");
        assert!(v_wave.is_file());
        let v_vcd = out.join("counter_tb_verilator.vcd");
        let v_status = toolchain
            .command(Tool::Fst2vcd)
            .arg("-f")
            .arg(v_wave)
            .arg("-o")
            .arg(&v_vcd)
            .status()
            .unwrap();
        assert!(v_status.success());
        let v_vcd_text = fs::read_to_string(&v_vcd).unwrap();
        assert!(v_vcd_text.contains("D_ctr_q"));
    }

    let _ = fs::remove_dir_all(out);
}

#[test]
fn sv_bench_classifies_error_assert_fatal_missing_finish_and_compile_error() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let (mut workspace, _) = load_io_v2_demo();
    let out = temp_dir("sv_bench_failures");
    let staged = stage(&mut workspace, out.join("staged")).unwrap();

    let err_tb = out.join("err_tb.sv");
    fs::write(
        &err_tb,
        "`timescale 1ns/1ps\nmodule err_tb; initial begin #5; $error(\"explicit error\"); $finish; end endmodule\n",
    )
    .unwrap();

    let assert_tb = out.join("assert_tb.sv");
    fs::write(
        &assert_tb,
        "`timescale 1ns/1ps\nmodule assert_tb; initial begin #5; assert (1 == 0) else $error(\"bad assert\"); $finish; end endmodule\n",
    )
    .unwrap();

    let fatal_tb = out.join("fatal_tb.sv");
    fs::write(
        &fatal_tb,
        "`timescale 1ns/1ps\nmodule fatal_tb; initial begin #5; $fatal(1, \"fatal stop\"); end endmodule\n",
    )
    .unwrap();

    let no_finish_tb = out.join("no_finish_tb.sv");
    fs::write(
        &no_finish_tb,
        "`timescale 1ns/1ps\nmodule no_finish_tb; initial begin #5; $display(\"forgot finish\"); end endmodule\n",
    )
    .unwrap();

    let compile_err_tb = out.join("compile_err_tb.sv");
    fs::write(
        &compile_err_tb,
        "module compile_err_tb; assign = ???; endmodule\n",
    )
    .unwrap();

    let mut simulators = vec![Simulator::Icarus];
    if matches!(toolchain.cxx, CxxStatus::Available { .. }) {
        simulators.push(Simulator::Verilator);
    }

    for sim in simulators {
        let opts = SimOptions {
            out_dir: out.join(format!("{sim:?}")),
            simulator: Some(sim),
            trace: Trace::None,
            ..SimOptions::default()
        };

        let r_err = run_sv_bench(&staged, &err_tb, &toolchain, &opts);
        assert_eq!(r_err.status, TestStatus::Failed, "{sim:?}: {r_err:#?}");
        assert!(
            r_err.output.contains("explicit error"),
            "{sim:?}: {r_err:#?}"
        );

        let r_assert = run_sv_bench(&staged, &assert_tb, &toolchain, &opts);
        assert_eq!(
            r_assert.status,
            TestStatus::Failed,
            "{sim:?}: {r_assert:#?}"
        );
        assert!(
            r_assert.output.contains("bad assert"),
            "{sim:?}: {r_assert:#?}"
        );

        let r_fatal = run_sv_bench(&staged, &fatal_tb, &toolchain, &opts);
        assert_eq!(r_fatal.status, TestStatus::Failed, "{sim:?}: {r_fatal:#?}");
        assert!(
            r_fatal.output.contains("fatal stop"),
            "{sim:?}: {r_fatal:#?}"
        );

        let r_nofin = run_sv_bench(&staged, &no_finish_tb, &toolchain, &opts);
        assert_eq!(r_nofin.status, TestStatus::Failed, "{sim:?}: {r_nofin:#?}");
        assert!(
            r_nofin.message.as_deref().unwrap_or("").contains("$finish"),
            "{sim:?}: {r_nofin:#?}"
        );

        let r_compile = run_sv_bench(&staged, &compile_err_tb, &toolchain, &opts);
        assert_eq!(
            r_compile.status,
            TestStatus::Errored,
            "{sim:?}: {r_compile:#?}"
        );
    }

    // Missing compiler for Verilator reports Errored clearly.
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
    let r_no_cxx = run_sv_bench(&staged, &err_tb, &no_cxx, &v_opts);
    assert_eq!(r_no_cxx.status, TestStatus::Errored);
    assert!(
        r_no_cxx
            .message
            .as_deref()
            .unwrap_or("")
            .contains("ALCHITRY_CXX")
    );

    let _ = fs::remove_dir_all(out);
}
