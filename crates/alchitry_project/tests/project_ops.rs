use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use alchitry_boards::Board;
use alchitry_library::ComponentLibrary;
use alchitry_project::{
    FileRole, ImportConflictPolicy, ImportFileCategory, ImportFileKind, ImportFileOptions,
    ImportPlanEntry, ImportedFileDisposition, NewFileKind, ProjectVersion, Workspace,
    add_project_components, copy_component_to_project, create_project_file, delete_project_file,
    delete_project_ip_core, import_project_file, import_project_files, plan_project_file_imports,
    register_project_file, rename_project_file, save_project_as, set_project_board,
    sync_project_ip_cores, upgrade_project,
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

fn setup_clean_copy() -> (TestDirectory, PathBuf, PathBuf) {
    let temp = TestDirectory::new();
    let source = temp.0.join("source_project");
    copy_directory(fixture_project().parent().unwrap(), &source);
    let alp = source.join("clean.alp");
    (temp, source, alp)
}

#[test]
fn create_project_file_creates_and_registers_all_file_kinds() {
    let (_temp, _source, alp) = setup_clean_copy();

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
}

#[test]
fn create_project_file_rejects_traversal_wrong_extension_and_collisions_atomically() {
    let (temp, _source, alp) = setup_clean_copy();
    create_project_file(
        &alp,
        "source/new_module.luc",
        NewFileKind::Lucid,
        "module new_module {}\n",
    )
    .unwrap();

    let joined = create_project_file(
        &alp,
        Path::new("source").join("joined_module.luc"),
        NewFileKind::Lucid,
        "module joined_module {}\n",
    )
    .unwrap();
    assert!(joined.exists());
    let json = fs::read_to_string(&alp).unwrap();
    assert!(json.contains("\"path\": \"source/joined_module.luc\""));

    let before = fs::read(&alp).unwrap();
    assert!(create_project_file(&alp, "../escape.luc", NewFileKind::Lucid, "").is_err());
    assert!(
        create_project_file(
            &alp,
            Path::new("..").join("escape.luc"),
            NewFileKind::Lucid,
            ""
        )
        .is_err()
    );
    assert!(create_project_file(&alp, "source/wrong.sv", NewFileKind::Lucid, "").is_err());
    assert!(create_project_file(&alp, "source/new_module.luc", NewFileKind::Lucid, "").is_err());
    assert_eq!(fs::read(&alp).unwrap(), before);
    assert!(!temp.0.join("escape.luc").exists());
}

#[test]
fn register_project_file_adds_existing_file_and_rejects_duplicates() {
    let (_temp, source, alp) = setup_clean_copy();
    fs::write(source.join("source/manual.v"), "module manual; endmodule\n").unwrap();
    register_project_file(&alp, "source/manual.v", NewFileKind::SystemVerilog).unwrap();
    assert!(register_project_file(&alp, "source/manual.v", NewFileKind::SystemVerilog).is_err());
    assert!(register_project_file(&alp, "source/missing.v", NewFileKind::SystemVerilog).is_err());
}

#[test]
fn rename_project_file_updates_disk_and_manifest_and_rejects_invalid_targets() {
    let (temp, source, alp) = setup_clean_copy();
    let lucid = create_project_file(
        &alp,
        "source/new_module.luc",
        NewFileKind::Lucid,
        "module new_module {}\n",
    )
    .unwrap();
    let xdc =
        create_project_file(&alp, "constraints/board.xdc", NewFileKind::Xdc, "# xdc\n").unwrap();
    let sv = create_project_file(
        &alp,
        "source/core.sv",
        NewFileKind::SystemVerilog,
        "module core; endmodule\n",
    )
    .unwrap();

    let renamed = rename_project_file(&alp, &lucid, "renamed_module").unwrap();
    assert_eq!(renamed, source.join("source/renamed_module.luc"));
    assert!(renamed.is_file() && !lucid.exists());
    assert!(
        project_json(&alp)["project"]["sourceFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["file"]["path"] == "source/renamed_module.luc")
    );

    let renamed_xdc = rename_project_file(&alp, &xdc, "custom_pins").unwrap();
    assert_eq!(renamed_xdc, source.join("constraints/custom_pins.xdc"));
    assert!(rename_project_file(&alp, &renamed_xdc, "bad.pcf").is_err());

    // Compatible .sv <-> .v extension swap is allowed.
    let as_v = rename_project_file(&alp, &sv, "core_legacy.v").unwrap();
    assert_eq!(as_v, source.join("source/core_legacy.v"));
    let back_sv = rename_project_file(&alp, &as_v, "core_modern.sv").unwrap();
    assert_eq!(back_sv, source.join("source/core_modern.sv"));

    // Invalid targets: incompatible ext, existing file, same name, Windows reserved, external file.
    assert!(rename_project_file(&alp, &renamed, "new_module.sv").is_err());
    assert!(rename_project_file(&alp, &renamed, "alchitry_top").is_err());
    assert!(rename_project_file(&alp, &renamed, "renamed_module").is_err());
    assert!(rename_project_file(&alp, &renamed, "CON").is_err());
    assert!(rename_project_file(&alp, &renamed, "nul").is_err());
    assert!(rename_project_file(&alp, &renamed, "COM1").is_err());

    let outside = temp.0.join("outside.luc");
    fs::write(&outside, "module outside {}\n").unwrap();
    assert!(rename_project_file(&alp, &outside, "moved").is_err());
}

#[test]
fn delete_project_file_removes_file_from_disk_and_manifest() {
    let (_temp, _source, alp) = setup_clean_copy();
    let lucid = create_project_file(
        &alp,
        "source/to_delete.luc",
        NewFileKind::Lucid,
        "module to_delete {}\n",
    )
    .unwrap();

    delete_project_file(&alp, &lucid).unwrap();
    assert!(!lucid.exists());
    assert!(
        !project_json(&alp)["project"]["sourceFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["file"]["path"] == "source/to_delete.luc")
    );
}

#[test]
fn delete_project_file_handles_components_unregistered_and_external_refs() {
    let (temp, source, alp) = setup_clean_copy();
    let external = temp.0.join("external_shared.luc");
    fs::write(&external, "module external_shared {}\n").unwrap();

    let mut json = project_json(&alp);
    let sources = json["project"]["sourceFiles"].as_array_mut().unwrap();
    sources.push(json!({
        "file": { "type": "DiskFile", "path": "../external_shared.luc" }
    }));
    fs::write(&alp, serde_json::to_vec_pretty(&json).unwrap()).unwrap();

    // Component removal removes from manifest only.
    delete_project_file(
        &alp,
        "alchitry-component:/Conditioning/reset_conditioner.luc",
    )
    .unwrap();
    assert!(
        !project_json(&alp)["project"]["sourceFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["file"]["type"] == "Component")
    );

    // External DiskFile removal removes from manifest without deleting the file outside project_root.
    delete_project_file(&alp, &external).unwrap();
    assert!(external.is_file());
    assert!(
        !project_json(&alp)["project"]["sourceFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["file"]["path"] == "../external_shared.luc")
    );

    // Unregistered file returns NotFound error.
    let err = delete_project_file(&alp, source.join("source/unregistered.luc")).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn adding_components_registers_sources_and_constraints_idempotently() {
    let temp = TestDirectory::new();
    let alp = temp.0.join("components.alp");
    fs::write(
        &alp,
        serde_json::to_vec_pretty(&json!({
            "project": {
                "type": "V1.3",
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
        serde_json::to_vec_pretty(
            &json!({"project": {"type": "V1.3", "board": "Alchitry Au", "sourceFiles": []}}),
        )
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
        serde_json::to_vec_pretty(
            &json!({"project": {"type": "V1.3", "board": "Alchitry Au", "sourceFiles": []}}),
        )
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
    assert_eq!(project["type"], "V1.4");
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
fn syncing_ip_core_without_stub_omits_stub_field_and_reports_p0010() {
    let temp = TestDirectory::new();
    let alp = temp.0.join("mig_broken.alp");
    fs::write(
        &alp,
        serde_json::to_vec_pretty(
            &json!({"project": {"type": "V1.3", "board": "Alchitry Au V2 (35T)", "sourceFiles": []}}),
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
}

#[test]
fn deleting_ip_core_removes_it_from_project_and_disk() {
    let temp = TestDirectory::new();
    let alp = temp.0.join("mig_delete.alp");
    fs::write(
        &alp,
        serde_json::to_vec_pretty(
            &json!({"project": {"type": "V1.3", "board": "Alchitry Au V2 (35T)", "sourceFiles": []}}),
        )
        .unwrap(),
    )
    .unwrap();
    let cores = temp.0.join("cores");
    let mig = cores.join("mig_7series_0");
    fs::create_dir_all(&mig).unwrap();
    fs::write(mig.join("mig_7series_0.xci"), "{}").unwrap();
    fs::create_dir_all(cores.join("managed_ip_project")).unwrap();

    sync_project_ip_cores(&alp).unwrap();
    delete_project_ip_core(&alp, "mig_7series_0").unwrap();

    let project = project_json(&alp)["project"].clone();
    assert!(project["ipCores"].as_array().unwrap().is_empty());
    assert!(!mig.exists());
    assert!(cores.join("managed_ip_project").exists());
}

#[test]
fn delete_project_ip_core_rejects_missing_core_and_never_deletes_unsafe_dirs() {
    let temp = TestDirectory::new();
    let alp = temp.0.join("unsafe_ip.alp");
    let cores = temp.0.join("cores");
    for protected in ["managed_ip_project", "ip_user_files", ".Xil"] {
        fs::create_dir_all(cores.join(protected)).unwrap();
    }
    let outside = temp.0.join("keep_me");
    fs::create_dir_all(&outside).unwrap();

    fs::write(
        &alp,
        serde_json::to_vec_pretty(&json!({
            "project": {
                "type": "V1.3",
                "sourceFiles": [],
                "ipCores": [
                    { "name": "managed_ip_project", "files": [] },
                    { "name": "ip_user_files", "files": [] },
                    { "name": ".Xil", "files": [] },
                    { "name": "../keep_me", "files": [] }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Missing core fails with NotFound.
    let err = delete_project_ip_core(&alp, "nonexistent").unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);

    // Unsafe names remove manifest entry without touching protected/traversal dirs on disk.
    for name in ["managed_ip_project", "ip_user_files", ".Xil", "../keep_me"] {
        delete_project_ip_core(&alp, name).unwrap();
    }
    assert!(cores.join("managed_ip_project").is_dir());
    assert!(cores.join("ip_user_files").is_dir());
    assert!(cores.join(".Xil").is_dir());
    assert!(outside.is_dir());
}

#[test]
fn sync_project_ip_cores_handles_missing_cores_dir_missing_xci_and_fallback_stub() {
    let temp = TestDirectory::new();
    let alp = temp.0.join("sync_edge.alp");
    fs::write(
        &alp,
        serde_json::to_vec_pretty(
            &json!({"project": {"type": "V1.3", "sourceFiles": [], "ipCores": [{"name": "stale"}]}}),
        )
        .unwrap(),
    )
    .unwrap();

    // Missing `cores/` directory produces empty scan and clears ipCores.
    let empty_scan = sync_project_ip_cores(&alp).unwrap();
    assert!(empty_scan.found.is_empty());
    assert!(empty_scan.missing_xci.is_empty());
    assert!(
        project_json(&alp)["project"]["ipCores"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Add one core missing XCI and one core with a differently-named fallback *_stub.v.
    let cores = temp.0.join("cores");
    fs::create_dir_all(cores.join("no_xci_core")).unwrap();
    fs::write(cores.join("no_xci_core/readme.txt"), "hi").unwrap();

    let fallback = cores.join("my_fifo");
    fs::create_dir_all(&fallback).unwrap();
    fs::write(fallback.join("my_fifo.xci"), "{}").unwrap();
    fs::write(
        fallback.join("alt_name_stub.v"),
        "module my_fifo; endmodule\n",
    )
    .unwrap();

    let scan = sync_project_ip_cores(&alp).unwrap();
    assert_eq!(scan.missing_xci, ["no_xci_core"]);
    assert_eq!(scan.found, ["my_fifo"]);
    assert!(scan.missing_stub.is_empty());
    assert_eq!(
        project_json(&alp)["project"]["ipCores"][0]["stub"]["path"],
        "cores/my_fifo/alt_name_stub.v"
    );
}

#[test]
fn save_project_as_skips_generated_assets_and_supports_bare_project_data() {
    let temp = TestDirectory::new();
    let source = temp.0.join("BareSource");
    fs::create_dir_all(source.join("source")).unwrap();
    fs::write(source.join("source/top.luc"), "module top () {}\n").unwrap();
    for ignored in [".git", "build", "target", "__pycache__"] {
        fs::create_dir_all(source.join(ignored)).unwrap();
        fs::write(source.join(ignored).join("junk.bin"), "x").unwrap();
    }
    fs::write(source.join("cache.pyc"), "bytecode").unwrap();

    let source_alp = source.join("bare.alp");
    fs::write(
        &source_alp,
        serde_json::to_vec_pretty(&json!({
            "type": "V1.3",
            "projectName": "BareSource",
            "board": "Au",
            "sourceFiles": [{ "file": { "type": "DiskFile", "path": "source/top.luc" }, "top": true }]
        }))
        .unwrap(),
    )
    .unwrap();

    let dest = temp.0.join("BareCopy");
    let copied_alp = save_project_as(&source_alp, &dest).unwrap();
    assert!(dest.join("source/top.luc").is_file());
    for ignored in [".git", "build", "target", "__pycache__"] {
        assert!(!dest.join(ignored).exists(), "{ignored} should be skipped");
    }
    assert!(!dest.join("cache.pyc").exists());
    assert_eq!(project_json(&copied_alp)["type"], "V1.4");
    assert_eq!(project_json(&copied_alp)["projectName"], "BareCopy");
}

#[test]
fn add_project_components_strips_prefix_and_routes_native_constraints() {
    let temp = TestDirectory::new();
    let alp = temp.0.join("comp_routes.alp");
    fs::write(
        &alp,
        serde_json::to_vec_pretty(
            &json!({"project": {"type": "V1.3", "sourceFiles": [], "constraintFiles": []}}),
        )
        .unwrap(),
    )
    .unwrap();

    let paths = [
        "alchitry-component:/Conditioning/reset_conditioner.luc".to_owned(),
        "alchitry-component:/Constraints/pins.xdc".to_owned(),
        "Constraints/pins.pcf".to_owned(),
        "Constraints/timing.sdc".to_owned(),
    ];
    add_project_components(&alp, &paths).unwrap();

    let project = project_json(&alp)["project"].clone();
    assert_eq!(
        project["sourceFiles"][0]["file"]["path"],
        "Conditioning/reset_conditioner.luc"
    );
    let constraints: Vec<&str> = project["constraintFiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["file"]["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        constraints,
        [
            "Constraints/pins.xdc",
            "Constraints/pins.pcf",
            "Constraints/timing.sdc"
        ]
    );
}

#[test]
fn all_project_saves_write_version_v1_4() {
    use alchitry_project::set_project_bitstream_xdc;

    let write_legacy_project = |dir: &Path, version: Option<&str>| -> PathBuf {
        fs::create_dir_all(dir.join("source")).unwrap();
        fs::write(dir.join("source/top.luc"), "module top () {}\n").unwrap();
        let alp = dir.join("legacy.alp");
        let mut project = json!({
            "projectName": "Legacy",
            "board": "Alchitry Au",
            "sourceFiles": [
                { "file": { "type": "DiskFile", "path": "source/top.luc" }, "top": true }
            ]
        });
        if let Some(version) = version {
            project["type"] = Value::String(version.to_owned());
        }
        fs::write(
            &alp,
            serde_json::to_vec_pretty(&json!({ "project": project })).unwrap(),
        )
        .unwrap();
        alp
    };

    let temp = TestDirectory::new();

    // create_project_file
    let alp = write_legacy_project(&temp.0.join("p_create"), Some("V1.0"));
    let created = create_project_file(
        &alp,
        "source/added.luc",
        NewFileKind::Lucid,
        "module added () {}\n",
    )
    .unwrap();
    assert_eq!(project_json(&alp)["project"]["type"], "V1.4");

    // rename_project_file (reset version to V1.1 first)
    let mut json = project_json(&alp);
    json["project"]["type"] = json!("V1.1");
    fs::write(&alp, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    let renamed = rename_project_file(&alp, &created, "renamed").unwrap();
    assert_eq!(project_json(&alp)["project"]["type"], "V1.4");

    // delete_project_file (reset version to V1.2 first)
    let mut json = project_json(&alp);
    json["project"]["type"] = json!("V1.2");
    fs::write(&alp, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    delete_project_file(&alp, &renamed).unwrap();
    assert_eq!(project_json(&alp)["project"]["type"], "V1.4");

    // register_project_file
    let dir = temp.0.join("p_register");
    let alp = write_legacy_project(&dir, Some("V1.3"));
    fs::write(dir.join("source/manual.luc"), "module manual () {}\n").unwrap();
    register_project_file(&alp, "source/manual.luc", NewFileKind::Lucid).unwrap();
    assert_eq!(project_json(&alp)["project"]["type"], "V1.4");

    // add_project_components
    let alp = write_legacy_project(&temp.0.join("p_components"), Some("V1.3"));
    add_project_components(&alp, &["Conditioning/reset_conditioner.luc".to_owned()]).unwrap();
    assert_eq!(project_json(&alp)["project"]["type"], "V1.4");

    // set_project_board
    let alp = write_legacy_project(&temp.0.join("p_board"), Some("V1.2"));
    set_project_board(&alp, Board::CuV2).unwrap();
    assert_eq!(project_json(&alp)["project"]["type"], "V1.4");

    // set_project_bitstream_xdc (default XDC)
    let alp = write_legacy_project(&temp.0.join("p_xdc"), Some("V1.3"));
    let defaults = alchitry_project::default_board_bitstream_xdc(Board::Au);
    set_project_bitstream_xdc(&alp, Board::Au, &defaults).unwrap();
    assert_eq!(project_json(&alp)["project"]["type"], "V1.4");

    // sync_project_ip_cores and delete_project_ip_core
    let dir = temp.0.join("p_ip");
    let alp = write_legacy_project(&dir, Some("V1.3"));
    let core_dir = dir.join("cores/clk_wiz_0");
    fs::create_dir_all(&core_dir).unwrap();
    fs::write(core_dir.join("clk_wiz_0.xci"), "{}").unwrap();
    sync_project_ip_cores(&alp).unwrap();
    assert_eq!(project_json(&alp)["project"]["type"], "V1.4");

    let mut json = project_json(&alp);
    json["project"]["type"] = json!("V1.3");
    fs::write(&alp, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    delete_project_ip_core(&alp, "clk_wiz_0").unwrap();
    assert_eq!(project_json(&alp)["project"]["type"], "V1.4");

    // save_project_as
    let alp = write_legacy_project(&temp.0.join("p_save_as"), Some("V1.0"));
    let copied = save_project_as(&alp, temp.0.join("CopiedProject")).unwrap();
    assert_eq!(project_json(&copied)["project"]["type"], "V1.4");
}

#[test]
fn project_ops_reject_incompatible_versions_without_modifying_files() {
    let temp = TestDirectory::new();
    for (dir_name, project) in [
        (
            "future_minor",
            json!({"project": {"type": "V1.5", "projectName": "Future", "board": "Alchitry Au", "sourceFiles": []}}),
        ),
        (
            "future_major",
            json!({"project": {"type": "V2.0", "projectName": "Future", "board": "Alchitry Au", "sourceFiles": []}}),
        ),
        (
            "missing_version",
            json!({"project": {"projectName": "Missing", "board": "Alchitry Au", "sourceFiles": []}}),
        ),
        (
            "bad_version",
            json!({"project": {"type": "1.4", "projectName": "Bad", "board": "Alchitry Au", "sourceFiles": []}}),
        ),
    ] {
        let dir = temp.0.join(dir_name);
        fs::create_dir_all(&dir).unwrap();
        let alp = dir.join("project.alp");
        let original = serde_json::to_vec_pretty(&project).unwrap();
        fs::write(&alp, &original).unwrap();

        let err = upgrade_project(&alp).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(set_project_board(&alp, Board::Cu).is_err());
        assert!(save_project_as(&alp, temp.0.join(format!("{dir_name}_copy"))).is_err());
        assert_eq!(fs::read(&alp).unwrap(), original);
    }
}

#[test]
fn upgrade_project_migrates_v1_0_through_v1_4() {
    let temp = TestDirectory::new();
    let dir = temp.0.join("v1_0_project");
    fs::create_dir_all(dir.join("source")).unwrap();
    fs::create_dir_all(dir.join("constraint")).unwrap();
    fs::write(
        dir.join("source/alchitryTop.luc"),
        "module alchitryTop (input clk, output ioSeg[8], output ioSel[4]) {\n    sig mySignal\n}\n",
    )
    .unwrap();
    fs::write(dir.join("constraint/myPins.acf"), "pin mySignal A1\n").unwrap();
    let alp = dir.join("legacy.alp");
    fs::write(
        &alp,
        serde_json::to_vec_pretty(&json!({
            "project": {
                "type": "V1.0",
                "projectName": "Legacy V1.0",
                "board": "Alchitry Au",
                "sourceFiles": [
                    { "file": { "type": "DiskFile", "path": "source/alchitryTop.luc" }, "top": true },
                    { "file": { "type": "Component", "path": "Conditioning/resetConditioner.luc" } }
                ],
                "constraintFiles": [
                    { "file": { "type": "DiskFile", "path": "constraint/myPins.acf" } },
                    { "file": { "type": "Component", "path": "Constraints/io.acf" } }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let upgraded_from = upgrade_project(&alp).unwrap();
    assert_eq!(upgraded_from, Some(ProjectVersion::V1_0));

    // Second upgrade is a no-op once already on V1.4.
    assert_eq!(upgrade_project(&alp).unwrap(), None);

    let json = project_json(&alp);
    let project = &json["project"];
    assert_eq!(project["type"], "V1.4");
    assert_eq!(project["ipCores"], json!([]));
    assert_eq!(
        project["sourceFiles"][0]["file"]["path"],
        "source/alchitry_top.luc"
    );
    assert_eq!(
        project["sourceFiles"][1]["file"]["path"],
        "Conditioning/reset_conditioner.luc"
    );
    assert_eq!(
        project["constraintFiles"][0]["file"]["path"],
        "constraint/my_pins.acf"
    );
    assert_eq!(
        project["constraintFiles"][1]["file"]["path"],
        "Constraints/io_v1.acf"
    );

    assert!(!dir.join("source/alchitryTop.luc").exists());
    assert!(!dir.join("constraint/myPins.acf").exists());
    assert_eq!(
        fs::read_to_string(dir.join("source/alchitry_top.luc")).unwrap(),
        "module alchitry_top (input clk, output io_segment[8], output io_select[4]) {\n    sig my_signal\n}\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("constraint/my_pins.acf")).unwrap(),
        "pin my_signal A1\n"
    );
}

#[test]
fn copy_component_to_project_replaces_builtin_source_verilog_and_constraint_components() {
    let temp = TestDirectory::new();
    let dir = temp.0.join("copy_components");
    fs::create_dir_all(dir.join("source")).unwrap();
    fs::write(
        dir.join("source/alchitry_top.luc"),
        "module alchitry_top (input clk, input rst_n) {\n    reset_conditioner reset_cond(.clk(clk), .in(!rst_n))\n    always {}\n}\n",
    )
    .unwrap();
    let alp = dir.join("copy_components.alp");
    fs::write(
        &alp,
        serde_json::to_vec_pretty(&json!({
            "project": {
                "type": "V1.4",
                "projectName": "Copy Components",
                "board": "Alchitry Au V2",
                "sourceFiles": [
                    { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true },
                    { "file": { "type": "Component", "path": "Conditioning/reset_conditioner.luc" } },
                    { "file": { "type": "Component", "path": "Memory/simple_ram.v" } }
                ],
                "constraintFiles": [
                    { "file": { "type": "Component", "path": "Constraints/alchitry.acf" } }
                ],
                "ipCores": []
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let reset_text =
        "module reset_conditioner #(STAGES = 4) (input clk, input in, output out) {}\n";
    let local_reset = copy_component_to_project(
        &alp,
        "alchitry-component:/Conditioning/reset_conditioner.luc",
        reset_text,
    )
    .unwrap();
    assert_eq!(local_reset, dir.join("source/reset_conditioner.luc"));
    assert_eq!(fs::read_to_string(&local_reset).unwrap(), reset_text);

    let ram_text = "module simple_ram (); endmodule\n";
    let local_ram =
        copy_component_to_project(&alp, "alchitry-component:/Memory/simple_ram.v", ram_text)
            .unwrap();
    assert_eq!(local_ram, dir.join("source/simple_ram.v"));
    assert_eq!(fs::read_to_string(&local_ram).unwrap(), ram_text);

    let acf_text = "pin clk CLOCK;\n";
    let local_acf = copy_component_to_project(
        &alp,
        "alchitry-component:/Constraints/alchitry.acf",
        acf_text,
    )
    .unwrap();
    assert_eq!(local_acf, dir.join("constraint/alchitry.acf"));
    assert_eq!(fs::read_to_string(&local_acf).unwrap(), acf_text);

    let json = project_json(&alp);
    assert_eq!(
        json["project"]["sourceFiles"],
        json!([
            { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true },
            { "file": { "type": "DiskFile", "path": "source/reset_conditioner.luc" } },
            { "file": { "type": "DiskFile", "path": "source/simple_ram.v" } }
        ])
    );
    assert_eq!(
        json["project"]["constraintFiles"],
        json!([
            { "file": { "type": "DiskFile", "path": "constraint/alchitry.acf" } }
        ])
    );

    let mut workspace = Workspace::new_empty();
    let info = workspace.load_project(
        &alp,
        fs::read_to_string(&alp).unwrap(),
        &ComponentLibrary::default(),
    );
    assert!(info.files.iter().all(|file| file.role != FileRole::Library));
    assert_eq!(
        info.files
            .iter()
            .filter(|file| file.path.ends_with("reset_conditioner.luc"))
            .count(),
        1
    );
}

#[test]
fn copy_component_to_project_handles_user_library_and_rejects_collisions_or_unregistered() {
    let temp = TestDirectory::new();
    let user_lib = temp.0.join("user_lib");
    let custom_dir = user_lib.join("Custom");
    fs::create_dir_all(&custom_dir).unwrap();
    let user_component = custom_dir.join("my_filter.luc");
    let original_user_text = "module my_filter (input clk) {}\n";
    fs::write(&user_component, original_user_text).unwrap();

    let dir = temp.0.join("user_lib_project");
    fs::create_dir_all(dir.join("source")).unwrap();
    fs::write(
        dir.join("source/alchitry_top.luc"),
        "module alchitry_top () {}\n",
    )
    .unwrap();
    fs::write(dir.join("source/existing.luc"), "// keep me\n").unwrap();
    let alp = dir.join("user_lib_project.alp");
    fs::write(
        &alp,
        serde_json::to_vec_pretty(&json!({
            "project": {
                "type": "V1.4",
                "projectName": "User Lib Project",
                "board": "Alchitry Au V2",
                "sourceFiles": [
                    { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true },
                    { "file": { "type": "Component", "path": "Custom/my_filter.luc" } },
                    { "file": { "type": "Component", "path": "Custom/existing.luc" } }
                ],
                "constraintFiles": [],
                "ipCores": []
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Colliding local file on disk is rejected without overwriting disk or modifying .alp.
    let before_alp = fs::read_to_string(&alp).unwrap();
    let err = copy_component_to_project(
        &alp,
        "alchitry-component:/Custom/existing.luc",
        "// should not overwrite\n",
    )
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(
        fs::read_to_string(dir.join("source/existing.luc")).unwrap(),
        "// keep me\n"
    );
    assert_eq!(fs::read_to_string(&alp).unwrap(), before_alp);

    // Unregistered component is rejected without creating a file.
    let err = copy_component_to_project(
        &alp,
        "alchitry-component:/Pulses/edge_detector.luc",
        "module edge_detector () {}\n",
    )
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    assert!(!dir.join("source/edge_detector.luc").exists());

    // User-library component copies locally without removing or modifying the library file.
    let local_filter =
        copy_component_to_project(&alp, &user_component, original_user_text).unwrap();
    assert_eq!(local_filter, dir.join("source/my_filter.luc"));
    assert_eq!(
        fs::read_to_string(&local_filter).unwrap(),
        original_user_text
    );
    assert_eq!(
        fs::read_to_string(&user_component).unwrap(),
        original_user_text
    );

    let json = project_json(&alp);
    assert_eq!(
        json["project"]["sourceFiles"],
        json!([
            { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true },
            { "file": { "type": "DiskFile", "path": "source/my_filter.luc" } },
            { "file": { "type": "Component", "path": "Custom/existing.luc" } }
        ])
    );
}

#[test]
fn import_project_files_copies_external_sources_and_constraints_and_loads_in_workspace() {
    let (_temp, project_root, alp) = setup_clean_copy();
    let external = TestDirectory::new();

    let luc_src = external.0.join("pwm.luc");
    let sv_src = external.0.join("uart-tx.SV");
    let v_src = external.0.join("fifo.v");
    let svh_src = external.0.join("defs.svh");
    let acf_src = external.0.join("board-pins.acf");
    let xdc_src = external.0.join("Timing.XDC");

    fs::write(&luc_src, "module pwm () {\n}\n").unwrap();
    fs::write(&sv_src, "module uart_tx;\nendmodule\n").unwrap();
    fs::write(&v_src, "module fifo;\nendmodule\n").unwrap();
    fs::write(&svh_src, "`define DATA_WIDTH 8\n").unwrap();
    fs::write(&acf_src, "// external constraints\n").unwrap();
    fs::write(&xdc_src, "# timing xdc\n").unwrap();

    let plan = plan_project_file_imports(
        &alp,
        &[
            &luc_src, &sv_src, &v_src, &svh_src, &acf_src, &xdc_src, &luc_src,
        ],
        None,
    )
    .unwrap();
    // Exact duplicate source path is deduplicated cleanly.
    assert_eq!(plan.entries.len(), 6);
    assert!(
        plan.entries
            .iter()
            .all(|entry| matches!(entry, ImportPlanEntry::ReadyToCopy { .. }))
    );

    let imported = import_project_files(
        &alp,
        &[&luc_src, &sv_src, &v_src, &svh_src, &acf_src, &xdc_src],
        ImportFileOptions::default(),
    )
    .unwrap();
    assert_eq!(imported.len(), 6);
    assert_eq!(imported[0].relative_path, Path::new("source/pwm.luc"));
    assert_eq!(imported[0].disposition, ImportedFileDisposition::Copied);
    // Uppercase extensions are normalized to lowercase when copied.
    assert_eq!(imported[1].relative_path, Path::new("source/uart-tx.sv"));
    assert_eq!(imported[2].relative_path, Path::new("source/fifo.v"));
    assert_eq!(imported[3].relative_path, Path::new("source/defs.svh"));
    assert_eq!(
        imported[4].relative_path,
        Path::new("constraint/board-pins.acf")
    );
    assert_eq!(
        imported[5].relative_path,
        Path::new("constraint/Timing.xdc")
    );

    for item in &imported {
        assert!(item.path.is_file());
    }
    assert_eq!(
        fs::read_to_string(project_root.join("source/pwm.luc")).unwrap(),
        "module pwm () {\n}\n"
    );
    assert_eq!(
        fs::read_to_string(project_root.join("constraint/Timing.xdc")).unwrap(),
        "# timing xdc\n"
    );

    let mut workspace = Workspace::new();
    let info = workspace.load_project(
        alp.clone(),
        fs::read_to_string(&alp).unwrap(),
        &ComponentLibrary::default(),
    );
    for item in &imported {
        assert!(
            info.files.iter().any(|file| file.path == item.path),
            "expected {} to load in workspace",
            item.path.display()
        );
    }
}

#[test]
fn import_project_file_registers_untracked_in_project_file_in_place_and_detects_already_registered()
{
    let (_temp, project_root, alp) = setup_clean_copy();
    let sub_dir = project_root.join("source/sub");
    fs::create_dir_all(&sub_dir).unwrap();
    let untracked = sub_dir.join("existing_helper.luc");
    fs::write(&untracked, "module existing_helper () {\n}\n").unwrap();

    let already = project_root.join("source/alchitry_top.luc");
    let plan = plan_project_file_imports(&alp, &[&untracked, &already], None).unwrap();
    assert_eq!(
        plan.entries,
        vec![
            ImportPlanEntry::ReadyToRegisterInPlace {
                source: untracked.clone(),
                relative_path: PathBuf::from("source/sub/existing_helper.luc"),
                kind: ImportFileKind::Lucid,
            },
            ImportPlanEntry::AlreadyRegistered {
                source: already.clone(),
                relative_path: PathBuf::from("source/alchitry_top.luc"),
                kind: ImportFileKind::Lucid,
            },
        ]
    );

    let imported = import_project_file(&alp, &untracked, ImportFileOptions::default()).unwrap();
    assert_eq!(
        imported.disposition,
        ImportedFileDisposition::RegisteredInPlace
    );
    assert_eq!(
        imported.relative_path,
        Path::new("source/sub/existing_helper.luc")
    );
    // Did not duplicate into source/existing_helper.luc.
    assert!(!project_root.join("source/existing_helper.luc").exists());

    // Attempting to import it a second time fails cleanly as AlreadyExists.
    let err = import_project_file(&alp, &untracked, ImportFileOptions::default()).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
}

#[test]
fn import_project_files_conflict_policies_error_overwrite_and_rename() {
    let (_temp, project_root, alp) = setup_clean_copy();
    let external = TestDirectory::new();

    // Create an existing registered file and an existing untracked file.
    let registered_existing = create_project_file(
        &alp,
        "source/helper.luc",
        NewFileKind::Lucid,
        "module helper () { // old\n}\n",
    )
    .unwrap();
    let untracked_existing = project_root.join("constraint/pins.acf");
    fs::create_dir_all(untracked_existing.parent().unwrap()).unwrap();
    fs::write(&untracked_existing, "// untracked old\n").unwrap();

    let ext_helper = external.0.join("helper.luc");
    let ext_pins = external.0.join("pins.acf");
    fs::write(&ext_helper, "module helper () { // new\n}\n").unwrap();
    fs::write(&ext_pins, "// imported pins\n").unwrap();

    let plan = plan_project_file_imports(&alp, &[&ext_helper, &ext_pins], None).unwrap();
    assert_eq!(
        plan.entries,
        vec![
            ImportPlanEntry::Conflict {
                source: ext_helper.clone(),
                destination: registered_existing.clone(),
                relative_path: PathBuf::from("source/helper.luc"),
                kind: ImportFileKind::Lucid,
                already_registered: true,
            },
            ImportPlanEntry::Conflict {
                source: ext_pins.clone(),
                destination: untracked_existing.clone(),
                relative_path: PathBuf::from("constraint/pins.acf"),
                kind: ImportFileKind::Acf,
                already_registered: false,
            },
        ]
    );

    // Default Error policy fails atomically without changing disk or .alp.
    let before_alp = fs::read_to_string(&alp).unwrap();
    let err = import_project_files(
        &alp,
        &[&ext_helper, &ext_pins],
        ImportFileOptions::default(),
    )
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read_to_string(&alp).unwrap(), before_alp);
    assert_eq!(
        fs::read_to_string(&registered_existing).unwrap(),
        "module helper () { // old\n}\n"
    );

    // Rename policy creates helper_1.luc and pins_1.acf without touching originals.
    let renamed = import_project_files(
        &alp,
        &[&ext_helper, &ext_pins],
        ImportFileOptions {
            category_filter: None,
            conflict_policy: ImportConflictPolicy::Rename,
        },
    )
    .unwrap();
    assert_eq!(renamed[0].relative_path, Path::new("source/helper_1.luc"));
    assert_eq!(renamed[0].disposition, ImportedFileDisposition::RenamedCopy);
    assert_eq!(renamed[1].relative_path, Path::new("constraint/pins_1.acf"));
    assert_eq!(
        fs::read_to_string(&registered_existing).unwrap(),
        "module helper () { // old\n}\n"
    );

    // Overwrite policy replaces both files on disk and registers only the previously unregistered one.
    let source_count_before = project_json(&alp)["project"]["sourceFiles"]
        .as_array()
        .unwrap()
        .len();
    let constraint_count_before = project_json(&alp)["project"]["constraintFiles"]
        .as_array()
        .unwrap()
        .len();
    let overwritten = import_project_files(
        &alp,
        &[&ext_helper, &ext_pins],
        ImportFileOptions {
            category_filter: None,
            conflict_policy: ImportConflictPolicy::Overwrite,
        },
    )
    .unwrap();
    assert_eq!(overwritten.len(), 2);
    assert!(
        overwritten
            .iter()
            .all(|item| item.disposition == ImportedFileDisposition::Overwritten)
    );
    assert_eq!(
        fs::read_to_string(&registered_existing).unwrap(),
        "module helper () { // new\n}\n"
    );
    assert_eq!(
        fs::read_to_string(&untracked_existing).unwrap(),
        "// imported pins\n"
    );
    let json = project_json(&alp);
    // helper.luc was already registered -> no duplicate entry.
    assert_eq!(
        json["project"]["sourceFiles"].as_array().unwrap().len(),
        source_count_before
    );
    // pins.acf was untracked on disk -> newly registered in constraintFiles.
    assert_eq!(
        json["project"]["constraintFiles"].as_array().unwrap().len(),
        constraint_count_before + 1
    );
}

#[test]
fn import_project_files_enforces_category_board_utf8_and_batch_name_collisions() {
    let (_temp, _project_root, alp) = setup_clean_copy();
    // Fixture clean project uses Alchitry Au (Artix7).
    let external = TestDirectory::new();
    let dir_a = external.0.join("a");
    let dir_b = external.0.join("b");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();

    let good_luc = dir_a.join("good.luc");
    let dup_luc = dir_b.join("good.luc");
    let acf = dir_a.join("pins.acf");
    let pcf = dir_a.join("lattice.pcf");
    let xdc = dir_a.join("xilinx.xdc");
    let txt = dir_a.join("notes.txt");
    let binary = dir_a.join("binary.luc");

    fs::write(&good_luc, "module good () {}\n").unwrap();
    fs::write(&dup_luc, "module good_b () {}\n").unwrap();
    fs::write(&acf, "// acf\n").unwrap();
    fs::write(&pcf, "# pcf\n").unwrap();
    fs::write(&xdc, "# xdc\n").unwrap();
    fs::write(&txt, "hello\n").unwrap();
    fs::write(&binary, [0xff, 0xfe, 0x00, 0x80]).unwrap();

    // Category filter rejects constraint files when importing sources and vice versa.
    assert!(
        import_project_file(
            &alp,
            &acf,
            ImportFileOptions {
                category_filter: Some(ImportFileCategory::Source),
                conflict_policy: ImportConflictPolicy::Error,
            },
        )
        .is_err()
    );
    assert!(
        import_project_file(
            &alp,
            &good_luc,
            ImportFileOptions {
                category_filter: Some(ImportFileCategory::Constraint),
                conflict_policy: ImportConflictPolicy::Error,
            },
        )
        .is_err()
    );

    // Unsupported extension and invalid UTF-8 are rejected.
    assert!(import_project_file(&alp, &txt, ImportFileOptions::default()).is_err());
    assert!(import_project_file(&alp, &binary, ImportFileOptions::default()).is_err());

    // Artix7 board rejects PCF, accepts XDC.
    assert!(import_project_file(&alp, &pcf, ImportFileOptions::default()).is_err());
    assert!(import_project_file(&alp, &xdc, ImportFileOptions::default()).is_ok());

    // Switching to Cu (iCE40) rejects XDC, accepts PCF.
    set_project_board(&alp, Board::Cu).unwrap();
    let xdc2 = dir_b.join("other.xdc");
    fs::write(&xdc2, "# xdc2\n").unwrap();
    assert!(import_project_file(&alp, &xdc2, ImportFileOptions::default()).is_err());
    assert!(import_project_file(&alp, &pcf, ImportFileOptions::default()).is_ok());

    // Two distinct external files with the same name in one batch: rejected by plan and Error/Overwrite.
    let plan = plan_project_file_imports(&alp, &[&good_luc, &dup_luc], None).unwrap();
    assert!(matches!(
        plan.entries[0],
        ImportPlanEntry::ReadyToCopy { .. }
    ));
    assert!(matches!(plan.entries[1], ImportPlanEntry::Invalid { .. }));
    assert!(
        import_project_files(&alp, &[&good_luc, &dup_luc], ImportFileOptions::default()).is_err()
    );
    // Atomicity: good.luc was NOT left behind on disk after batch failure.
    assert!(!_project_root.join("source/good.luc").exists());
}
