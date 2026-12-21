use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use alchitry_boards::Board;
use alchitry_build::{
    Artix7Backend, BuildConfig, build, generate_mig_core, initialize_template_ip_cores,
    regenerate_ip_cores, resolve_vivado_executable,
};
use alchitry_diagnostics::Severity;
use alchitry_library::{ComponentLibrary, create_project, list_templates};
use alchitry_project::{
    Workspace, delete_project_ip_core, set_project_board, sync_project_ip_cores,
};

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new(name: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "alchitry-vivado-ip-test-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        let project_dir = path.join(name);
        fs::create_dir_all(&project_dir).expect("create test project dir");
        Self(path)
    }

    fn project_dir(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Reads the configured `vivado_path` from the same `gui_settings.json` file
/// that `alchitry_gui::settings::SettingsStore::load_default()` uses.
fn gui_configured_vivado_path() -> Option<PathBuf> {
    let settings_path = dirs::config_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("alchitry")
        .join("gui_settings.json");
    fs::read_to_string(&settings_path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|json| json.get("vivado_path")?.as_str().map(PathBuf::from))
        .filter(|path| !path.as_os_str().is_empty())
}

fn resolve_gui_vivado_for_test() -> Option<Option<PathBuf>> {
    let configured = gui_configured_vivado_path();
    match resolve_vivado_executable(configured.as_deref()) {
        Ok(exe) => {
            eprintln!("Using Vivado executable: {}", exe.display());
            Some(configured)
        }
        Err(error) => {
            eprintln!("Vivado is not available ({error}); skipping Vivado IP integration test");
            None
        }
    }
}

fn write_minimal_project(project_dir: &Path, board: Board) -> PathBuf {
    fs::create_dir_all(project_dir.join("source")).unwrap();
    fs::create_dir_all(project_dir.join("constraint")).unwrap();
    fs::write(
        project_dir.join("source/alchitry_top.luc"),
        "module alchitry_top (input clk, output led) {\n    always {\n        led = clk\n    }\n}\n",
    )
    .unwrap();
    fs::write(
        project_dir.join("constraint/pins.acf"),
        "pin clk C11;\npin led K13;\n",
    )
    .unwrap();
    let alp = project_dir.join("Hello RAM Test.alp");
    let json = serde_json::json!({
        "project": {
            "type": "V1.3",
            "projectName": "Hello RAM Test",
            "board": board.name(),
            "sourceFiles": [
                { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true }
            ],
            "constraintFiles": [
                { "file": { "type": "DiskFile", "path": "constraint/pins.acf" } }
            ],
            "ipCores": []
        }
    });
    fs::write(&alp, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    alp
}

fn assert_mig_core_healthy(alp: &Path, expected_board: Board) {
    let scan = sync_project_ip_cores(alp).expect("sync_project_ip_cores");
    assert_eq!(scan.found, ["mig_7series_0"]);
    assert!(
        scan.missing_stub.is_empty(),
        "MIG core is missing its synthesis stub: {scan:?}"
    );
    assert!(
        scan.missing_xci.is_empty(),
        "MIG core is missing its XCI file: {scan:?}"
    );

    let mut workspace = Workspace::new();
    let info = workspace.load_project(
        alp.to_path_buf(),
        fs::read_to_string(alp).unwrap(),
        &ComponentLibrary::default(),
    );
    assert_eq!(info.board, Some(expected_board));
    assert_eq!(info.ip_cores.len(), 1);
    let mig = &info.ip_cores[0];
    assert_eq!(mig.name, "mig_7series_0");
    assert!(mig.stub.is_some(), "expected MIG stub to load");
    assert!(mig.xci.is_some(), "expected MIG XCI to load");
    assert_eq!(
        mig.part.as_deref().map(str::to_ascii_lowercase),
        Some(expected_board.fpga_part().to_ascii_lowercase()),
        "MIG core part should match target board {expected_board}"
    );

    let diagnostics = workspace.diagnostics();
    let ip_diagnostics: Vec<_> = diagnostics
        .iter()
        .filter(|d| matches!(d.code, "P0001" | "P0010" | "P0011" | "P0012"))
        .collect();
    assert!(
        ip_diagnostics.is_empty(),
        "unexpected IP/project diagnostics after MIG generation for {expected_board}: {ip_diagnostics:#?}"
    );
}

#[test]
#[ignore = "requires Vivado"]
fn mig_generation_board_switch_and_delete_recreate_work_in_paths_with_spaces() {
    let Some(vivado_path) = resolve_gui_vivado_for_test() else {
        return;
    };
    let cancelled = AtomicBool::new(false);
    let temp = TestDirectory::new("Hello RAM Test");
    let project_dir = temp.project_dir("Hello RAM Test");
    let cores_dir = project_dir.join("cores");
    let alp = write_minimal_project(&project_dir, Board::AuV2T35);

    // 1. Generate MIG core in a project path containing spaces.
    let mut log = String::new();
    let status = generate_mig_core(
        Board::AuV2T35,
        &cores_dir,
        vivado_path.as_deref(),
        &cancelled,
        |line| {
            log.push_str(line);
            log.push('\n');
        },
    )
    .unwrap_or_else(|error| {
        panic!("initial MIG generation failed: {error}\n--- Vivado log ---\n{log}")
    });
    assert!(status.success(), "initial MIG status: {status}\n{log}");
    assert_mig_core_healthy(&alp, Board::AuV2T35);

    // 2. Switch board target (different FPGA and package/pinout) and regenerate MIG.
    set_project_board(&alp, Board::PtV2T100).unwrap();
    let mig_xci = cores_dir.join("mig_7series_0").join("mig_7series_0.xci");
    let mut regen_log = String::new();
    let regen_status = regenerate_ip_cores(
        Board::PtV2T100,
        &cores_dir,
        &[mig_xci],
        vivado_path.as_deref(),
        &cancelled,
        |line| {
            regen_log.push_str(line);
            regen_log.push('\n');
        },
    )
    .unwrap_or_else(|error| {
        panic!("MIG regeneration on board switch failed: {error}\n--- Vivado log ---\n{regen_log}")
    });
    assert!(
        regen_status.success(),
        "board switch MIG status: {regen_status}\n{regen_log}"
    );
    assert_mig_core_healthy(&alp, Board::PtV2T100);

    // 3. Delete the MIG core (leaving managed_ip_project.xpr pointing to the deleted XCI)
    //    and generate a fresh MIG core for another board.
    delete_project_ip_core(&alp, "mig_7series_0").unwrap();
    assert!(!cores_dir.join("mig_7series_0").exists());
    set_project_board(&alp, Board::AuV2T50).unwrap();
    let mut recreate_log = String::new();
    let recreate_status = generate_mig_core(
        Board::AuV2T50,
        &cores_dir,
        vivado_path.as_deref(),
        &cancelled,
        |line| {
            recreate_log.push_str(line);
            recreate_log.push('\n');
        },
    )
    .unwrap_or_else(|error| {
        panic!("MIG recreation after delete failed: {error}\n--- Vivado log ---\n{recreate_log}")
    });
    assert!(
        recreate_status.success(),
        "recreate MIG status: {recreate_status}\n{recreate_log}"
    );
    assert_mig_core_healthy(&alp, Board::AuV2T50);
}

#[test]
#[ignore = "requires Vivado"]
fn au_35t_hd_gpu_demo_switches_to_50t_and_builds() {
    let Some(vivado_path) = resolve_gui_vivado_for_test() else {
        return;
    };
    let cancelled = AtomicBool::new(false);
    let template = list_templates()
        .expect("list bundled templates")
        .into_iter()
        .find(|template| template.name == "Hd GPU")
        .expect("Hd GPU template exists");
    assert!(template.requires_mig, "Hd GPU template should require MIG");
    assert!(template.compatible_boards.contains(&Board::AuV2T35));
    assert!(template.compatible_boards.contains(&Board::AuV2T50));

    let temp = TestDirectory::new("workspace");
    let project_dir = temp.project_dir("Hd GPU Demo");
    let alp = create_project(&template.id, "Hd GPU Demo", Board::AuV2T35, &project_dir)
        .expect("create Hd GPU project for Au V2 (35T)");
    let cores_dir = project_dir.join("cores");

    // 1. Initialize all template IP cores (initial.tcl + MIG) for Au V2 (35T).
    let mut init_log = String::new();
    let init_status = initialize_template_ip_cores(
        Board::AuV2T35,
        &cores_dir,
        template.requires_mig,
        vivado_path.as_deref(),
        &cancelled,
        |line| {
            init_log.push_str(line);
            init_log.push('\n');
        },
    )
    .unwrap_or_else(|error| {
        panic!("Hd GPU initial IP generation failed: {error}\n--- Vivado log ---\n{init_log}")
    });
    assert!(
        init_status.success(),
        "init status: {init_status}\n{init_log}"
    );

    let expected_cores = [
        "clk_wiz_0",
        "clk_wiz_hd",
        "cordic",
        "div_gen_0",
        "div_gen_16_16",
        "fifo_generator_0",
        "mig_7series_0",
        "sqrt_calc",
    ];
    let assert_all_cores_healthy = |expected_board: Board| -> (Workspace, Vec<PathBuf>) {
        let scan = sync_project_ip_cores(&alp).expect("sync_project_ip_cores");
        assert_eq!(scan.found, expected_cores);
        assert!(
            scan.missing_stub.is_empty(),
            "IP cores missing synthesis stubs for {expected_board}: {scan:?}"
        );
        assert!(
            scan.missing_xci.is_empty(),
            "IP cores missing XCI files for {expected_board}: {scan:?}"
        );

        let mut workspace = Workspace::new();
        let info = workspace.load_project(
            alp.clone(),
            fs::read_to_string(&alp).unwrap(),
            &ComponentLibrary::default(),
        );
        assert_eq!(info.board, Some(expected_board));
        assert_eq!(info.ip_cores.len(), expected_cores.len());
        let mut xci_files = Vec::new();
        for core in &info.ip_cores {
            assert!(
                core.stub.is_some(),
                "IP core {} missing stub for {expected_board}",
                core.name
            );
            let xci = core
                .xci
                .clone()
                .unwrap_or_else(|| panic!("IP core {} missing XCI", core.name));
            assert_eq!(
                core.part.as_deref().map(str::to_ascii_lowercase),
                Some(expected_board.fpga_part().to_ascii_lowercase()),
                "IP core {} part should match {expected_board}",
                core.name
            );
            xci_files.push(xci);
        }
        let diagnostics = workspace.diagnostics();
        let errors: Vec<_> = diagnostics
            .iter()
            .filter(|d| {
                d.severity == Severity::Error
                    || matches!(d.code, "P0001" | "P0010" | "P0011" | "P0012")
            })
            .collect();
        assert!(
            errors.is_empty(),
            "unexpected diagnostics for Hd GPU on {expected_board}: {errors:#?}"
        );
        (workspace, xci_files)
    };

    let (_, xci_files) = assert_all_cores_healthy(Board::AuV2T35);

    // 2. Switch board target from Au V2 (35T) to Au V2 (50T) and regenerate all IP cores.
    set_project_board(&alp, Board::AuV2T50).unwrap();
    let mut regen_log = String::new();
    let regen_status = regenerate_ip_cores(
        Board::AuV2T50,
        &cores_dir,
        &xci_files,
        vivado_path.as_deref(),
        &cancelled,
        |line| {
            regen_log.push_str(line);
            regen_log.push('\n');
        },
    )
    .unwrap_or_else(|error| {
        panic!(
            "Hd GPU IP regeneration for Au V2 (50T) failed: {error}\n--- Vivado log ---\n{regen_log}"
        )
    });
    assert!(
        regen_status.success(),
        "regen status: {regen_status}\n{regen_log}"
    );

    let (mut workspace, _) = assert_all_cores_healthy(Board::AuV2T50);

    // 3. Build the full Hd GPU bitstream for Au V2 (50T) with Vivado.
    let build_dir = project_dir.join("build");
    let config = BuildConfig {
        vivado_path,
        artix7_backend: Artix7Backend::Vivado,
        ..Default::default()
    };
    let mut build_log = String::new();
    let result = build(&mut workspace, &build_dir, &config, &cancelled, |line| {
        build_log.push_str(line);
        build_log.push('\n');
    })
    .unwrap_or_else(|error| {
        panic!("Hd GPU build for Au V2 (50T) failed: {error}\n--- Vivado log ---\n{build_log}")
    });
    assert!(
        result.status.success(),
        "build status: {}\n{build_log}",
        result.status
    );
    let bitstream = result
        .bitstream
        .as_deref()
        .expect("build should produce a bitstream path");
    assert!(
        bitstream.is_file() && fs::metadata(bitstream).unwrap().len() > 0,
        "expected non-empty bitstream at {}",
        bitstream.display()
    );
}
