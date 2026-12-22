use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use alchitry_boards::Board;
use alchitry_library::ComponentLibrary;
use alchitry_project::{
    FileRole, NewFileKind, Workspace, add_project_components, create_project_file,
    delete_project_file, delete_project_ip_core, register_project_file, rename_project_file,
    save_project_as, set_project_board, sync_project_ip_cores,
};
use serde_json::{Value, json};

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "alchitry-project-ops-test-{}-{id}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        let path = path.canonicalize().unwrap();
        let path = if let Some(text) = path.to_str() {
            if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
                PathBuf::from(format!(r"\\{rest}"))
            } else if let Some(rest) = text.strip_prefix(r"\\?\")
                && rest.len() >= 2
                && rest.as_bytes()[0].is_ascii_alphabetic()
                && rest.as_bytes()[1] == b':'
            {
                PathBuf::from(rest)
            } else {
                path
            }
        } else {
            path
        };
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture_project() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/projects/clean/clean.alp")
}

fn copy_directory(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let output = destination.join(entry.file_name());
        if path.is_dir() {
            copy_directory(&path, &output);
        } else {
            fs::copy(path, output).unwrap();
        }
    }
}

fn project_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn creating_and_registering_files_preserves_roles_and_rejects_collisions() {
    let temp = TestDirectory::new();
    let source = temp.0.join("source_project");
    copy_directory(fixture_project().parent().unwrap(), &source);
    let alp = source.join("clean.alp");

    let lucid = create_project_file(
        &alp,
        "source/new_module.luc",
        NewFileKind::Lucid,
        "module new_module {}\n",
    )
    .unwrap();
    let system_verilog = create_project_file(
        &alp,
        "source/new_module.sv",
        NewFileKind::SystemVerilog,
        "module new_module; endmodule\n",
    )
    .unwrap();
    let constraint =
        create_project_file(&alp, "constraints/new_pins.acf", NewFileKind::Acf, "\n").unwrap();
    let xdc =
        create_project_file(&alp, "constraints/board.xdc", NewFileKind::Xdc, "# xdc\n").unwrap();
    let pcf =
        create_project_file(&alp, "constraints/board.pcf", NewFileKind::Pcf, "# pcf\n").unwrap();
    let sdc =
        create_project_file(&alp, "constraints/timing.sdc", NewFileKind::Sdc, "# sdc\n").unwrap();
    let testbench =
        create_project_file(&alp, "tests/new_test.py", NewFileKind::PythonTest, "\n").unwrap();
    let sv_testbench = create_project_file(
        &alp,
        "tests/new_tb.sv",
        NewFileKind::SystemVerilogTest,
        "module new_tb; initial $finish; endmodule\n",
    )
    .unwrap();
    let v_testbench = create_project_file(
        &alp,
        "tests/legacy_tb.v",
        NewFileKind::SystemVerilogTest,
        "module legacy_tb; initial $finish; endmodule\n",
    )
    .unwrap();
    assert!(
        lucid.is_file()
            && system_verilog.is_file()
            && constraint.is_file()
            && xdc.is_file()
            && pcf.is_file()
            && sdc.is_file()
            && testbench.is_file()
            && sv_testbench.is_file()
            && v_testbench.is_file()
    );

    let json = project_json(&alp);
    let project = &json["project"];
    assert_eq!(project["sourceFiles"].as_array().unwrap().len(), 4);
    assert_eq!(project["constraintFiles"].as_array().unwrap().len(), 5);
    assert_eq!(project["testFiles"].as_array().unwrap().len(), 3);
    assert_eq!(project["testFiles"][0]["file"]["path"], "tests/new_test.py");
    assert_eq!(project["testFiles"][1]["file"]["path"], "tests/new_tb.sv");
    assert_eq!(project["testFiles"][2]["file"]["path"], "tests/legacy_tb.v");

    let renamed_xdc = rename_project_file(&alp, &xdc, "custom_pins").unwrap();
    assert_eq!(renamed_xdc, source.join("constraints/custom_pins.xdc"));
    assert!(renamed_xdc.is_file() && !xdc.exists());
    assert!(rename_project_file(&alp, &renamed_xdc, "bad.pcf").is_err());
    delete_project_file(&alp, &renamed_xdc).unwrap();
    assert!(!renamed_xdc.exists());
    delete_project_file(&alp, &pcf).unwrap();
    delete_project_file(&alp, &sdc).unwrap();

    let mut workspace = Workspace::new();
    let info = workspace.load_project(
        alp.clone(),
        fs::read_to_string(&alp).unwrap(),
        &ComponentLibrary::default(),
    );
    assert!(
        info.files
            .iter()
            .any(|file| file.path == testbench && file.role == FileRole::Test)
    );
    assert!(
        info.files
            .iter()
            .any(|file| file.path == lucid && file.role == FileRole::Source)
    );

    let before = fs::read(&alp).unwrap();
    assert!(create_project_file(&alp, "../escape.luc", NewFileKind::Lucid, "").is_err());
    assert!(create_project_file(&alp, "source/wrong.sv", NewFileKind::Lucid, "").is_err());
    assert!(create_project_file(&alp, "source/new_module.luc", NewFileKind::Lucid, "").is_err());
    assert_eq!(fs::read(&alp).unwrap(), before);
    assert!(!temp.0.join("escape.luc").exists());

    fs::write(source.join("source/manual.v"), "module manual; endmodule\n").unwrap();
    register_project_file(&alp, "source/manual.v", NewFileKind::SystemVerilog).unwrap();
    assert!(register_project_file(&alp, "source/manual.v", NewFileKind::SystemVerilog).is_err());

    let renamed = rename_project_file(&alp, &lucid, "renamed_module").unwrap();
    assert_eq!(renamed, source.join("source/renamed_module.luc"));
    assert!(renamed.is_file() && !lucid.exists());
    assert!(
        rename_project_file(&alp, &renamed, "new_module.sv").is_err(),
        "renaming to incompatible extension should fail"
    );
    assert!(
        rename_project_file(&alp, &renamed, "alchitry_top").is_err(),
        "renaming onto existing file should fail"
    );
    let json = project_json(&alp);
    assert!(
        json["project"]["sourceFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["file"]["path"] == "source/renamed_module.luc")
    );

    delete_project_file(&alp, &renamed).unwrap();
    assert!(!renamed.exists());
    let json = project_json(&alp);
    assert!(
        !json["project"]["sourceFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["file"]["path"] == "source/renamed_module.luc")
    );
}

#[test]
fn adding_components_registers_sources_and_constraints_idempotently() {
    let temp = TestDirectory::new();
    let alp = temp.0.join("components.alp");
    fs::write(
        &alp,
        serde_json::to_vec_pretty(&json!({
            "project": {
                "sourceFiles": [],
                "constraintFiles": []
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let paths = [
        "Memory/ddr_arbiter.luc".to_owned(),
        "Constraints/alchitry.acf".to_owned(),
    ];

    add_project_components(&alp, &paths).unwrap();
    add_project_components(&alp, &paths).unwrap();

    let project = project_json(&alp)["project"].clone();
    assert_eq!(project["sourceFiles"].as_array().unwrap().len(), 1);
    assert_eq!(
        project["sourceFiles"][0],
        json!({"file": {"type": "Component", "path": "Memory/ddr_arbiter.luc"}})
    );
    assert_eq!(project["constraintFiles"].as_array().unwrap().len(), 1);
    assert_eq!(
        project["constraintFiles"][0],
        json!({"file": {"type": "Component", "path": "Constraints/alchitry.acf"}})
    );
}

#[test]
fn setting_project_board_persists_the_board_name_for_project_reload() {
    let temp = TestDirectory::new();
    let alp = temp.0.join("board.alp");
    fs::write(
        &alp,
        serde_json::to_vec_pretty(&json!({"project": {"board": "Alchitry Au", "sourceFiles": []}}))
            .unwrap(),
    )
    .unwrap();

    set_project_board(&alp, Board::CuV2).unwrap();

    let json = project_json(&alp);
    assert_eq!(json["project"]["board"], Board::CuV2.name());
    let mut workspace = Workspace::new();
    let info = workspace.load_project(
        alp.clone(),
        fs::read_to_string(&alp).unwrap(),
        &ComponentLibrary::default(),
    );
    assert_eq!(info.board, Some(Board::CuV2));
}

#[test]
fn syncing_project_ip_cores_scans_xci_and_stub_files_and_ignores_managed_project() {
    let temp = TestDirectory::new();
    let alp = temp.0.join("ip_scan.alp");
    fs::write(
        &alp,
        serde_json::to_vec_pretty(&json!({"project": {"board": "Alchitry Au", "sourceFiles": []}}))
            .unwrap(),
    )
    .unwrap();
    let cores = temp.0.join("cores");
    let clock = cores.join("clk_wiz_0");
    fs::create_dir_all(clock.join("nested")).unwrap();
    fs::write(clock.join("clk_wiz_0.xci"), "{}").unwrap();
    fs::write(
        clock.join("nested").join("clk_wiz_0_stub.v"),
        "module clk_wiz_0; endmodule\n",
    )
    .unwrap();
    fs::create_dir_all(cores.join("managed_ip_project")).unwrap();
    fs::write(cores.join("managed_ip_project").join("ignored.xci"), "{}").unwrap();

    let scan = sync_project_ip_cores(&alp).unwrap();

    assert_eq!(scan.found, ["clk_wiz_0"]);
    assert!(scan.missing_stub.is_empty());
    assert!(scan.missing_xci.is_empty());
    let project = project_json(&alp)["project"].clone();
    assert_eq!(project["ipCores"].as_array().unwrap().len(), 1);
    assert_eq!(project["ipCores"][0]["name"], "clk_wiz_0");
    assert_eq!(
        project["ipCores"][0]["stub"]["path"],
        "cores/clk_wiz_0/nested/clk_wiz_0_stub.v"
    );
    assert_eq!(
        project["ipCores"][0]["files"][0]["path"],
        "cores/clk_wiz_0/clk_wiz_0.xci"
    );

    let mut workspace = Workspace::new();
    let info = workspace.load_project(
        alp.clone(),
        fs::read_to_string(&alp).unwrap(),
        &ComponentLibrary::default(),
    );
    assert_eq!(info.ip_cores.len(), 1);
    assert_eq!(info.ip_cores[0].name, "clk_wiz_0");
}

#[test]
fn save_as_copies_local_assets_rebases_external_paths_and_preserves_json_fields() {
    let temp = TestDirectory::new();
    let source = temp.0.join("Original");
    copy_directory(fixture_project().parent().unwrap(), &source);
    let source_alp = source.join("clean.alp");
    let original_bytes = fs::read(&source_alp).unwrap();
    let external = temp.0.join("shared/external.luc");
    fs::create_dir_all(external.parent().unwrap()).unwrap();
    fs::write(&external, "module shared {}\n").unwrap();

    let mut json = project_json(&source_alp);
    json["project"]["futureMetadata"] = json!({"preserve": [1, "two"]});
    json["project"]["sourceFiles"]
        .as_array_mut()
        .unwrap()
        .push(json!({"file": {"type": "DiskFile", "path": "../shared/external.luc"}}));
    fs::write(&source_alp, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    let modified_source_bytes = fs::read(&source_alp).unwrap();

    let copies = temp.0.join("copies");
    fs::create_dir(&copies).unwrap();
    let destination = copies.join("Independent Copy");
    let copied_alp = save_project_as(&source_alp, &destination).unwrap();
    assert!(copied_alp.is_file());
    assert!(destination.join("source/alchitry_top.luc").is_file());
    assert!(destination.join("ip/clk_wiz_0.xci").is_file());
    assert_eq!(fs::read(&source_alp).unwrap(), modified_source_bytes);
    assert_ne!(original_bytes, fs::read(&source_alp).unwrap());

    let copied = project_json(&copied_alp);
    let project = &copied["project"];
    assert_eq!(project["projectName"], "Independent Copy");
    assert_eq!(project["futureMetadata"], json!({"preserve": [1, "two"]}));
    assert_eq!(
        project["sourceFiles"][0]["file"]["path"],
        "source/alchitry_top.luc"
    );
    assert_eq!(project["sourceFiles"][1]["file"]["type"], "Component");
    let external_path = project["sourceFiles"][2]["file"]["path"].as_str().unwrap();
    assert_eq!(
        destination.join(external_path).canonicalize().unwrap(),
        external.canonicalize().unwrap()
    );
    let ip_source = project["ipCores"][0]["files"][0]["path"].as_str().unwrap();
    assert_eq!(
        destination.join(ip_source).canonicalize().unwrap(),
        destination.join("ip/clk_wiz_0.xci").canonicalize().unwrap()
    );
}

#[test]
fn save_as_rejects_collisions_self_copy_and_missing_disk_references_without_partial_output() {
    let temp = TestDirectory::new();
    let source = temp.0.join("Original");
    copy_directory(fixture_project().parent().unwrap(), &source);
    let source_alp = source.join("clean.alp");
    let self_copy = source.join("Nested Copy");
    assert!(save_project_as(&source_alp, &self_copy).is_err());
    fs::create_dir(temp.0.join("Existing Copy")).unwrap();
    assert!(save_project_as(&source_alp, temp.0.join("Existing Copy")).is_err());

    let mut json = project_json(&source_alp);
    json["project"]["sourceFiles"]
        .as_array_mut()
        .unwrap()
        .push(json!({"file": {"type": "DiskFile", "path": "missing/external.luc"}}));
    fs::write(&source_alp, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    let destination = temp.0.join("Failed Copy");
    assert!(save_project_as(&source_alp, &destination).is_err());
    assert!(!destination.exists());
    assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
}

#[test]
fn syncing_ip_core_without_stub_omits_stub_field_and_deleting_core_removes_it_from_project_and_disk()
 {
    let temp = TestDirectory::new();
    let alp = temp.0.join("mig_broken.alp");
    fs::write(
        &alp,
        serde_json::to_vec_pretty(
            &json!({"project": {"board": "Alchitry Au V2 (35T)", "sourceFiles": []}}),
        )
        .unwrap(),
    )
    .unwrap();
    let cores = temp.0.join("cores");
    let mig = cores.join("mig_7series_0");
    fs::create_dir_all(&mig).unwrap();
    fs::write(mig.join("mig_7series_0.xci"), "{}").unwrap();
    fs::create_dir_all(cores.join("managed_ip_project")).unwrap();

    let scan = sync_project_ip_cores(&alp).unwrap();
    assert_eq!(scan.found, ["mig_7series_0"]);
    assert_eq!(scan.missing_stub, ["mig_7series_0"]);
    let project = project_json(&alp)["project"].clone();
    assert!(project["ipCores"][0].get("stub").is_none());

    let mut workspace = Workspace::new();
    workspace.load_project(
        alp.clone(),
        fs::read_to_string(&alp).unwrap(),
        &ComponentLibrary::default(),
    );
    let diagnostics = workspace.diagnostics();
    assert!(diagnostics.iter().any(|d| d.code == "P0010"));
    assert!(
        diagnostics
            .iter()
            .all(|d| !d.message.contains("DiskFile is missing its path")),
        "unexpected DiskFile diagnostic: {diagnostics:#?}"
    );

    delete_project_ip_core(&alp, "mig_7series_0").unwrap();
    let project = project_json(&alp)["project"].clone();
    assert!(project["ipCores"].as_array().unwrap().is_empty());
    assert!(!mig.exists());
    assert!(cores.join("managed_ip_project").exists());
}
