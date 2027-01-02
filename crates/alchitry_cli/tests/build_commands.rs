use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

struct TestDirectory(PathBuf);

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn test_directory() -> TestDirectory {
    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("target")
        .join(format!(
            "cli-build-test-{}-{}-{}",
            std::process::id(),
            NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    fs::create_dir_all(&root).unwrap();
    TestDirectory(root)
}

fn write_project(root: &Path, source: &str) -> PathBuf {
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/top.luc"), source).unwrap();
    let path = root.join("project.alp");
    fs::write(
        &path,
        r#"{"project":{"type":"V1.3","projectName":"CLI Test","board":"Alchitry Au","sourceFiles":[{"file":{"type":"DiskFile","path":"src/top.luc"},"top":true}]}}"#,
    )
    .unwrap();
    path
}

#[test]
fn translate_command_writes_systemverilog_and_name_map() {
    let directory = test_directory();
    let project = write_project(&directory.0, "module top () {}\n");
    let output_directory = directory.0.join("translated");

    let result = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .args([
            "translate",
            project.to_str().unwrap(),
            "--out",
            output_directory.to_str().unwrap(),
        ])
        .output()
        .unwrap();

    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let translated = fs::read_to_string(output_directory.join("top.sv")).unwrap();
    assert!(translated.contains("module top"));
    let name_map = fs::read_to_string(output_directory.join("name_map.json")).unwrap();
    assert!(name_map.contains("top"));
}

#[test]
fn translate_command_defaults_to_build_source_dir() {
    let directory = test_directory();
    let project = write_project(&directory.0, "module top () {}\n");

    let result = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .args(["translate", project.to_str().unwrap()])
        .output()
        .unwrap();

    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let default_dir = directory.0.join("build").join("source");
    assert!(default_dir.join("top.sv").is_file());
    assert!(default_dir.join("name_map.json").is_file());
}

#[test]
fn translate_command_exits_1_on_project_check_errors() {
    let directory = test_directory();
    let project = write_project(
        &directory.0,
        "module top (output result) {\n    always {\n        result = missing\n    }\n}\n",
    );

    let result = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .args(["translate", project.to_str().unwrap()])
        .output()
        .unwrap();

    assert_eq!(result.status.code(), Some(1));
    assert!(!directory.0.join("build").exists());
}

#[test]
fn build_command_refuses_semantic_errors_before_creating_build_files() {
    let directory = test_directory();
    let project = write_project(
        &directory.0,
        "module top (output result) {\n    always {\n        result = missing\n    }\n}\n",
    );

    let result = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .args(["build", project.to_str().unwrap()])
        .output()
        .unwrap();

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("error(s)"));
    assert!(!directory.0.join("build").exists());
}

#[test]
fn timing_command_reads_timing_report_json_and_supports_json_output() {
    let directory = test_directory();
    let project = write_project(&directory.0, "module top () {}\n");
    let build_dir = directory.0.join("build");
    fs::create_dir_all(&build_dir).unwrap();
    fs::write(
        build_dir.join("timing_summary_routed.rpt"),
        "WNS(ns): -0.75 TNS(ns): -1.50 WHS(ns): 0.08 THS(ns): 0.0",
    )
    .unwrap();

    let human = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .args(["timing", project.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(
        human.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&human.stderr)
    );
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(
        stdout.contains("Timing constraints met: false") && stdout.contains("-0.750 ns"),
        "{stdout}"
    );

    let json_out = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .args(["timing", project.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(
        json_out.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(parsed["timing"]["status"], "failed");
    assert_eq!(parsed["timing"]["constraints_met"], false);
}

#[test]
fn translate_and_build_commands_respect_custom_components_directory() {
    let directory = test_directory();
    let comp_dir = directory.0.join("custom_components");
    fs::create_dir_all(comp_dir.join("Custom")).unwrap();
    fs::write(
        comp_dir.join("Custom/sv_inv.sv"),
        "module sv_inv (\n    input logic a,\n    output logic y\n);\n    assign y = ~a;\nendmodule\n",
    )
    .unwrap();

    fs::create_dir_all(directory.0.join("src")).unwrap();
    fs::write(
        directory.0.join("src/top.luc"),
        "module top (\n    input a,\n    output y\n) {\n    sv_inv inv\n    always {\n        inv.a = a\n        y = inv.y\n    }\n}\n",
    )
    .unwrap();
    let project = directory.0.join("project.alp");
    fs::write(
        &project,
        r#"{"project":{"type":"V1.3","projectName":"Custom Comp Test","board":"Alchitry Au","sourceFiles":[{"file":{"type":"DiskFile","path":"src/top.luc"},"top":true},{"file":{"type":"Component","path":"Custom/sv_inv.sv"}}]}}"#,
    )
    .unwrap();

    // Without --components, translate must fail because Custom/sv_inv.sv is missing.
    let missing_out = directory.0.join("out_missing");
    let missing = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .args([
            "translate",
            project.to_str().unwrap(),
            "--out",
            missing_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));

    // With --components, translate resolves the custom SV component cleanly.
    let ok_out = directory.0.join("out_ok");
    let ok = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .args([
            "translate",
            project.to_str().unwrap(),
            "--out",
            ok_out.to_str().unwrap(),
            "--components",
            comp_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "stderr: {}\nstdout: {}",
        String::from_utf8_lossy(&ok.stderr),
        String::from_utf8_lossy(&ok.stdout)
    );
    assert!(ok_out.join("top.sv").is_file());

    // Build without --components fails early with missing-component diagnostics, whereas
    // passing --components clears the diagnostic stage cleanly (though Vivado isn't installed).
    let build_missing = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .args([
            "build",
            project.to_str().unwrap(),
            "--vivado",
            directory.0.join("no_vivado").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!build_missing.status.success());
    let build_missing_stderr = String::from_utf8_lossy(&build_missing.stderr);
    let build_missing_stdout = String::from_utf8_lossy(&build_missing.stdout);
    assert!(
        build_missing_stderr.contains("error(s)")
            || build_missing_stdout.contains("Custom/sv_inv.sv"),
        "stdout: {build_missing_stdout}\nstderr: {build_missing_stderr}"
    );
    assert!(!directory.0.join("build").exists());

    let build_with_comp = Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .args([
            "build",
            project.to_str().unwrap(),
            "--components",
            comp_dir.to_str().unwrap(),
            "--vivado",
            directory.0.join("no_vivado").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!build_with_comp.status.success());
    let build_ok_stdout = String::from_utf8_lossy(&build_with_comp.stdout);
    let build_ok_stderr = String::from_utf8_lossy(&build_with_comp.stderr);
    assert!(
        !build_ok_stdout.contains("Custom/sv_inv.sv") && !build_ok_stderr.contains("error(s)"),
        "expected build --components to clear diagnostics cleanly;\nstdout: {build_ok_stdout}\nstderr: {build_ok_stderr}"
    );
    assert!(
        directory
            .0
            .join("build")
            .join("source")
            .join("top.sv")
            .is_file(),
        "expected build --components to stage translated sources;\nstdout: {build_ok_stdout}\nstderr: {build_ok_stderr}"
    );
}
