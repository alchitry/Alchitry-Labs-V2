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
