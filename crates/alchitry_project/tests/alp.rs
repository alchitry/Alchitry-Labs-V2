use std::path::{Path, PathBuf};

use alchitry_boards::Board;
use alchitry_diagnostics::{Origin, Severity};
use alchitry_library::ComponentLibrary;
use alchitry_project::{FileRole, Language, Workspace};
use text_size::TextSize;

fn clean_project_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/projects/clean/clean.alp")
}

#[test]
fn v2_project_loads_disk_component_constraint_and_ip_files() {
    let path = clean_project_path();
    let text = std::fs::read_to_string(&path).unwrap();
    let mut workspace = Workspace::new();
    let info = workspace.load_project(path.clone(), text, &ComponentLibrary::default());

    assert_eq!(info.name, "Clean Project");
    assert_eq!(info.board, Some(Board::Au));
    assert_eq!(info.top.as_deref(), Some("alchitry_top"));
    assert_eq!(info.ip_cores.len(), 1);
    assert_eq!(info.ip_cores[0].name, "clk_wiz_0");
    assert_eq!(
        workspace.file(info.ip_cores[0].stub.unwrap()).unwrap().role,
        FileRole::IpStub
    );
    assert_eq!(
        info.ip_cores[0].xci.as_deref(),
        Some(path.parent().unwrap().join("ip/clk_wiz_0.xci").as_path())
    );
    assert_eq!(
        info.ip_cores[0].vlnv.as_deref(),
        Some("xilinx.com:ip:clk_wiz:6.0")
    );
    assert_eq!(info.ip_cores[0].part.as_deref(), Some("xc7a35tftg256-1"));
    assert!(
        info.ip_cores[0]
            .sim_sources
            .iter()
            .any(|source| { source.ends_with("clk_wiz_0_sim_netlist.v") })
    );
    assert!(
        info.ip_cores[0]
            .files
            .iter()
            .any(|file| file.ends_with("clk_wiz_0.veo"))
    );
    assert!(info.files.iter().any(|file| {
        file.path.ends_with("reset_conditioner.luc") && file.role == FileRole::Library
    }));
    assert!(
        info.files
            .iter()
            .any(|file| { file.path.ends_with("clk_wiz_0.luc") && file.role == FileRole::IpStub })
    );
    let build_inputs = workspace.build_inputs();
    assert_eq!(build_inputs.board, Some(Board::Au));
    assert_eq!(build_inputs.top.as_deref(), Some("alchitry_top"));
    assert_eq!(build_inputs.ip_cores.len(), 1);
    assert!(
        build_inputs
            .source_files
            .iter()
            .all(|file| file.role != FileRole::IpStub)
    );

    let diagnostics = workspace.diagnostics();
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Severity::Error),
        "{diagnostics:#?}"
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "C0501")
    );

    workspace.set_board(Some(Board::Cu));
    let mismatch = workspace
        .diagnostics()
        .into_iter()
        .find(|diagnostic| diagnostic.code == alchitry_project::IP_PART_MISMATCH)
        .expect("expected IP core part mismatch diagnostic");
    assert_eq!(mismatch.severity, Severity::Error);
    assert_eq!(Some(mismatch.file), info.ip_cores[0].xci_file);
    assert_eq!(
        workspace.file(mismatch.file).unwrap().path,
        path.parent().unwrap().join("ip/clk_wiz_0.xci")
    );
}

#[test]
fn missing_ip_stub_and_xci_are_reported() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/projects/missing_ip/missing.alp");
    let text = r#"{"project":{"type":"V1.3","projectName":"Missing IP","board":"Alchitry Au","ipCores":[{"name":"missing_core"}]}}"#;
    let mut workspace = Workspace::new();
    workspace.load_project(path, text, &ComponentLibrary::default());

    let diagnostics = workspace.diagnostics();
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "P0010")
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "P0011")
    );
}

#[test]
fn null_ip_stub_does_not_report_disk_file_missing_path() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/projects/missing_ip/missing.alp");
    let text = r#"{"project":{"type":"V1.3","projectName":"Missing IP","board":"Alchitry Au","ipCores":[{"name":"mig_7series_0","stub":null,"files":[]}]}}"#;
    let mut workspace = Workspace::new();
    workspace.load_project(path, text, &ComponentLibrary::default());

    let diagnostics = workspace.diagnostics();
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "P0010")
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.message.contains("DiskFile is missing its path")),
        "unexpected DiskFile diagnostic: {diagnostics:#?}"
    );
}

#[test]
fn top_port_interface_uses_the_effective_top_override() {
    let mut workspace = Workspace::new();
    workspace
        .upsert_file(
            "tops.luc",
            "module first (input a) {}\nmodule selected (input b[4]) {}\n",
            FileRole::Source,
        )
        .unwrap();
    workspace.set_top(Some("selected".to_owned()));

    let diagnostics = workspace.diagnostics();
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Severity::Error),
        "{diagnostics:#?}"
    );

    let ports = workspace.top_ports().expect("effective top has ports");

    assert_eq!(ports.ports.len(), 1);
    assert_eq!(ports.ports[0].name, "b");
}

#[test]
fn ip_stub_declarations_are_navigation_targets_but_read_only() {
    let mut workspace = Workspace::new();
    let source = workspace
        .upsert_file(
            "top.luc",
            "module top () { ip_core core() }\n",
            FileRole::Source,
        )
        .unwrap();
    let stub = workspace
        .upsert_file("ip/ip_core.luc", "module ip_core () {}\n", FileRole::IpStub)
        .unwrap();
    let source_text = workspace.file(source).unwrap().text.clone();
    let offset = source_text.find("ip_core").unwrap();

    let definition = workspace
        .definition(source, TextSize::from(offset as u32))
        .expect("IP stub module should be a definition target");
    assert_eq!(definition.file, stub);
    assert!(
        workspace
            .rename(source, TextSize::from(offset as u32), "renamed_ip")
            .unwrap_err()
            .contains("read-only")
    );
}

#[test]
fn official_v1_0_template_envelope_loads_built_in_component_and_acf() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/projects/official_v1_0/base.alp");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut workspace = Workspace::new();
    let info = workspace.load_project(path, text, &ComponentLibrary::default());

    assert_eq!(info.name, "Base");
    assert_eq!(info.board, Some(Board::Au));
    assert_eq!(info.top.as_deref(), Some("alchitryTop"));
    assert!(info.files.iter().any(|file| {
        file.path.ends_with("reset_conditioner.luc") && file.role == FileRole::Library
    }));
    assert!(
        info.files
            .iter()
            .any(|file| { file.language == Language::Acf && file.role == FileRole::Library })
    );
    assert!(
        workspace
            .diagnostics()
            .iter()
            .all(|diagnostic| { diagnostic.code != "P0005" && diagnostic.code != "P0008" })
    );
}

#[test]
fn reloading_a_project_preserves_ids_for_unchanged_sources() {
    let path = clean_project_path();
    let text = std::fs::read_to_string(&path).unwrap();
    let library = ComponentLibrary::default();
    let mut workspace = Workspace::new();
    let first = workspace.load_project(path.clone(), text.clone(), &library);
    let ids = first
        .files
        .iter()
        .map(|file| (file.path.clone(), file.id))
        .collect::<Vec<_>>();

    let updated = text.replace("Clean Project", "Renamed Project");
    let second = workspace.load_project(path, updated, &library);
    assert_eq!(second.name, "Renamed Project");
    for (path, id) in ids {
        assert_eq!(
            second
                .files
                .iter()
                .find(|file| file.path == path)
                .unwrap()
                .id,
            id
        );
    }
}

#[test]
fn project_components_can_be_resolved_from_user_directories() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let user_components = root.join("../alchitry_library/test_data/user_components");
    let library = ComponentLibrary::new([user_components.clone()]);
    let text = r#"{
      "project": {
        "type": "V1.3",
        "projectName": "External Component",
        "board": "Au",
        "top": "user_top",
        "sourceFiles": [
          { "file": { "type": "StringFile", "path": "user_top.luc", "content": "module user_top () {}" } },
          { "file": { "type": "Component", "path": "customComponent.luc" } }
        ]
      }
    }"#;
    let path = root.join("test_data/projects/user_project.alp");
    let mut workspace = Workspace::new();
    let info = workspace.load_project(path, text, &library);
    assert_eq!(info.top.as_deref(), Some("user_top"));
    assert!(
        info.files.iter().any(|file| {
            file.path.ends_with("custom_component.luc") && file.role == FileRole::Library
        }),
        "{info:#?}"
    );
    assert!(workspace.component_source("customComponent.luc").is_some());
}

#[test]
fn native_constraint_formats_join_the_diagnostic_stream_as_info() {
    let path = clean_project_path();
    let text = std::fs::read_to_string(&path).unwrap();
    let mut workspace = Workspace::new();
    workspace.load_project(path, text, &ComponentLibrary::default());
    let file = workspace
        .upsert_file(
            "constraints/extra.xdc",
            "set_property PACKAGE_PIN A2",
            FileRole::Source,
        )
        .unwrap();
    let diagnostic = workspace
        .diagnostics()
        .into_iter()
        .find(|diagnostic| diagnostic.file == file && diagnostic.code == "C0999")
        .unwrap();
    assert_eq!(diagnostic.origin, Origin::Constraint);
    assert_eq!(diagnostic.severity, Severity::Info);
    assert!(diagnostic.range.is_empty());
    assert!(workspace.format(file).unwrap_err().contains("no formatter"));
}

#[test]
fn native_constraints_validate_board_family_and_pin_coverage() {
    // Pure XDC on Xilinx (Au): no missing-port coverage errors.
    let mut xilinx = Workspace::new();
    xilinx
        .upsert_file(
            "source/top.luc",
            "module top (input clk, output led) { always { led = clk } }\n",
            FileRole::Source,
        )
        .unwrap();
    let xdc = xilinx
        .upsert_file(
            "constraints/pins.xdc",
            "set_property PACKAGE_PIN N14 [get_ports {clk}]\nset_property PACKAGE_PIN K13 [get_ports {led}]\n",
            FileRole::Source,
        )
        .unwrap();
    xilinx.set_top(Some("top".to_owned()));
    xilinx.set_board(Some(Board::Au));
    let diags = xilinx.diagnostics();
    assert!(
        diags.iter().all(|d| d.severity != Severity::Error),
        "unexpected errors for pure XDC Xilinx project: {diags:#?}"
    );
    assert!(diags.iter().any(|d| d.file == xdc && d.code == "C0999"));

    // Adding PCF or SDC to a Xilinx project emits C0998 error.
    let bad_pcf = xilinx
        .upsert_file("constraints/wrong.pcf", "set_io clk P7\n", FileRole::Source)
        .unwrap();
    let bad_sdc = xilinx
        .upsert_file(
            "constraints/wrong.sdc",
            "create_clock -period 10 [get_ports clk]\n",
            FileRole::Source,
        )
        .unwrap();
    let diags = xilinx.diagnostics();
    assert!(
        diags
            .iter()
            .any(|d| d.file == bad_pcf && d.code == "C0998" && d.severity == Severity::Error)
    );
    assert!(
        diags
            .iter()
            .any(|d| d.file == bad_sdc && d.code == "C0998" && d.severity == Severity::Error)
    );

    // Pure PCF + SDC on Lattice (Cu): no missing-port coverage errors.
    let mut lattice = Workspace::new();
    lattice
        .upsert_file(
            "source/top.luc",
            "module top (input clk, output led) { always { led = clk } }\n",
            FileRole::Source,
        )
        .unwrap();
    let pcf = lattice
        .upsert_file(
            "constraints/pins.pcf",
            "set_io clk P7\nset_io led J11\n",
            FileRole::Source,
        )
        .unwrap();
    let sdc = lattice
        .upsert_file(
            "constraints/timing.sdc",
            "create_clock -name clk -period 10 [get_ports clk]\n",
            FileRole::Source,
        )
        .unwrap();
    lattice.set_top(Some("top".to_owned()));
    lattice.set_board(Some(Board::Cu));
    let diags = lattice.diagnostics();
    assert!(
        diags.iter().all(|d| d.severity != Severity::Error),
        "unexpected errors for PCF+SDC Lattice project: {diags:#?}"
    );
    assert!(diags.iter().any(|d| d.file == pcf && d.code == "C0999"));
    assert!(diags.iter().any(|d| d.file == sdc && d.code == "C0999"));

    // Removing PCF and leaving only SDC still checks pin coverage (SDC is timing-only).
    lattice.remove_file("constraints/pins.pcf");
    let diags = lattice.diagnostics();
    assert!(
        diags
            .iter()
            .any(|d| d.code == "C0501" && d.severity == Severity::Error),
        "SDC alone should still require pin constraints: {diags:#?}"
    );

    // Adding XDC to a Lattice project emits C0998 error.
    let bad_xdc = lattice
        .upsert_file(
            "constraints/wrong.xdc",
            "set_property PACKAGE_PIN N14 [get_ports clk]\n",
            FileRole::Source,
        )
        .unwrap();
    let diags = lattice.diagnostics();
    assert!(
        diags
            .iter()
            .any(|d| d.file == bad_xdc && d.code == "C0998" && d.severity == Severity::Error)
    );
}

#[test]
fn acf_ports_join_lucid_symbols_for_rename_and_definition() {
    let path = clean_project_path();
    let text = std::fs::read_to_string(&path).unwrap();
    let mut workspace = Workspace::new();
    let info = workspace.load_project(path, text, &ComponentLibrary::default());
    let acf = workspace
        .files()
        .find(|file| file.language == Language::Acf)
        .unwrap()
        .id;
    let port_offset = workspace.file(acf).unwrap().text.find("clk").unwrap();
    let offset = TextSize::from((port_offset + 1) as u32);

    let definition = workspace.definition(acf, offset).unwrap();
    assert!(definition.decl);
    assert_eq!(definition.file, info.top_file.unwrap());
    let references = workspace.references(acf, offset);
    assert_eq!(references.len(), 3);
    assert!(
        references
            .iter()
            .any(|reference| reference.language == Language::Acf)
    );
    assert!(
        references
            .iter()
            .any(|reference| reference.language == Language::Lucid)
    );

    let pin_offset = workspace
        .file(acf)
        .unwrap()
        .text
        .find("pin clk A2")
        .unwrap()
        + "pin clk ".len()
        + 1;
    let pin_definition = workspace.definition(acf, TextSize::from(pin_offset as u32));
    assert!(
        pin_definition.is_none(),
        "ACF pin name must not resolve to a definition"
    );
    assert!(
        workspace
            .rename(acf, TextSize::from(pin_offset as u32), "A3")
            .is_err()
    );

    let edits = workspace.rename(acf, offset, "clock").unwrap();
    assert_eq!(edits.len(), 3);
    assert!(edits.iter().any(|(file, _, _)| *file == acf));
    assert!(
        edits
            .iter()
            .any(|(file, _, _)| *file == info.top_file.unwrap())
    );
    assert!(workspace.format(acf).unwrap().contains("pin clk A2"));
}

#[test]
fn library_acf_pin_navigates_to_explicit_top_without_project() {
    let mut workspace = Workspace::new();
    let top = workspace
        .upsert_file("top.luc", "module top (input clk) {}\n", FileRole::Source)
        .unwrap();
    let acf = workspace
        .upsert_file(
            "alchitry-component:/Constraints/board.acf",
            "pin clk A2\n",
            FileRole::Library,
        )
        .unwrap();
    workspace.set_top(Some("top".to_owned()));

    let port_offset = TextSize::from("pin ".len() as u32 + 1);
    let definition = workspace
        .definition(acf, port_offset)
        .expect("library ACF port name should navigate to the top port");
    assert!(definition.decl);
    assert_eq!(definition.file, top);
    let pin_offset = TextSize::from(("pin clk ".len() + 1) as u32);
    assert!(
        workspace.definition(acf, pin_offset).is_none(),
        "library ACF board pin name must not be clickable"
    );
    assert!(
        workspace
            .rename(
                top,
                TextSize::from("module top (input ".len() as u32),
                "clock"
            )
            .unwrap_err()
            .contains("read-only")
    );
}

#[test]
fn project_load_diagnostics_locate_json_board_file_and_top_errors() {
    let text = r#"{
      "project": {
        "type": "V1.3",
        "projectName": "Missing Inputs",
        "board": "Unknown Board",
        "sourceFiles": [{
          "file": { "type": "DiskFile", "path": "missing/top.luc" },
          "top": true
        }]
      }
    }"#;
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/projects/missing.alp");
    let mut workspace = Workspace::new();
    let info = workspace.load_project(path, text, &ComponentLibrary::default());
    assert_eq!(info.board, None);
    let diagnostics = workspace.diagnostics();
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "P0004")
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "P0005")
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "P0006")
    );
    let missing = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "P0005")
        .unwrap();
    let file = workspace.file(missing.file).unwrap();
    assert!(
        file.text[usize::from(missing.range.start())..usize::from(missing.range.end())]
            .contains("missing/top.luc")
    );
}

#[test]
fn bare_project_data_and_systemverilog_top_files_are_supported() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/projects/sv_top");
    let project_path = root.join("sv_top.alp");
    let text = std::fs::read_to_string(&project_path).unwrap();
    let mut workspace = Workspace::new();
    let info = workspace.load_project(project_path, text, &ComponentLibrary::default());
    assert_eq!(info.top.as_deref(), Some("sv_top"));
    assert!(
        info.files
            .iter()
            .any(|file| file.language == Language::SystemVerilog)
    );
    assert!(
        workspace
            .diagnostics()
            .iter()
            .all(|diagnostic| diagnostic.code != "P0008")
    );

    let bare = r#"{
      "type": "V1.3",
      "projectName": "Bare ProjectData",
      "board": "Cu",
      "top": "bare_top",
      "sourceFiles": [{
        "file": { "type": "StringFile", "path": "bare_top.luc", "content": "module bare_top () {}" }
      }]
    }"#;
    let path = root.join("bare.alp");
    let info = workspace.load_project(path, bare, &ComponentLibrary::default());
    assert_eq!(info.name, "Bare ProjectData");
    assert_eq!(info.board, Some(Board::Cu));
    assert_eq!(info.top.as_deref(), Some("bare_top"));
    assert!(
        workspace
            .files()
            .any(|file| file.path.to_string_lossy().starts_with("alchitry-string:/"))
    );
}

#[test]
fn malformed_project_json_reports_a_positioned_diagnostic() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/projects/broken.alp");
    let mut workspace = Workspace::new();
    workspace.load_project(
        path.clone(),
        "{\n  \"project\": [\n",
        &ComponentLibrary::default(),
    );
    let diagnostics = workspace.diagnostics();
    let diagnostic = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "P0001")
        .unwrap();
    assert_eq!(workspace.file(diagnostic.file).unwrap().path, path);
    assert_eq!(diagnostic.range.start(), TextSize::from(17));
    assert!(diagnostic.range.is_empty());
}

#[test]
fn multiple_top_files_and_top_files_without_modules_are_reported() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/projects/multiple.alp");
    let text = r#"{
      "type": "V1.3",
      "projectName": "Multiple Tops",
      "board": "Au",
      "sourceFiles": [
        { "file": { "type": "StringFile", "path": "first.luc", "content": "module first () {}" }, "top": true },
        { "file": { "type": "StringFile", "path": "second.luc", "content": "module second () {}" }, "top": true }
      ]
    }"#;
    let mut workspace = Workspace::new();
    workspace.load_project(path, text, &ComponentLibrary::default());
    let diagnostics = workspace.diagnostics();
    let multiple = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "P0007")
        .unwrap();
    assert_eq!(multiple.labels.len(), 1);

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/projects/no_module.alp");
    let text = r#"{
      "project": {
        "type": "V1.3",
        "projectName": "No Module",
        "board": "Au",
        "sourceFiles": [{
          "file": { "type": "DiskFile", "path": "no_module/empty.luc" },
          "top": true
        }]
      }
    }"#;
    let mut workspace = Workspace::new();
    workspace.load_project(path, text, &ComponentLibrary::default());
    assert!(
        workspace
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.code == "P0008")
    );
}

#[test]
fn alp_test_files_are_tracked_and_excluded_from_build_inputs() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/projects/python_tests.alp");
    let text = r#"{
      "project": {
        "type": "V1.3",
        "projectName": "Test Files",
        "board": "Au",
        "top": "top",
        "sourceFiles": [{
          "file": { "type": "StringFile", "path": "top.luc", "content": "module top (input led) {}" }
        }],
        "testFiles": [
          { "file": { "type": "StringFile", "path": "tests/test_top.py", "content": "import alchitry\\n" } },
          { "file": { "type": "StringFile", "path": "tests/top_tb.sv", "content": "module top_tb; initial $finish; endmodule" } }
        ]
      }
    }"#;
    let mut workspace = Workspace::new();
    let info = workspace.load_project(path, text, &ComponentLibrary::default());

    assert_eq!(workspace.test_files().len(), 2);
    assert!(
        info.files
            .iter()
            .any(|file| file.language == Language::Python && file.role == FileRole::Test)
    );
    assert!(
        info.files
            .iter()
            .any(|file| file.language == Language::SystemVerilog && file.role == FileRole::Test)
    );
    assert!(
        workspace
            .build_inputs()
            .source_files
            .iter()
            .all(|file| file.role != FileRole::Test)
    );
    let diagnostics = workspace.diagnostics();
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Severity::Error),
        "{diagnostics:#?}"
    );
}

#[test]
fn bitstream_xdc_is_saved_only_when_deviating_from_defaults_and_bumps_version_to_v1_4() {
    use alchitry_project::{default_board_bitstream_xdc, set_project_bitstream_xdc};

    let dir = std::env::temp_dir().join(format!(
        "alchitry-bitstream-alp-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let alp_path = dir.join("bitstream.alp");
    std::fs::write(
        &alp_path,
        r#"{
  "template": null,
  "project": {
    "type": "V1.3",
    "projectName": "Bitstream Test",
    "board": "Alchitry Au",
    "sourceFiles": [
      { "file": { "type": "StringFile", "path": "top.luc", "content": "module top () {}\n" }, "top": true }
    ]
  }
}"#,
    )
    .unwrap();

    // Saving defaults keeps V1.3 and omits bitstreamXdc.
    let defaults = default_board_bitstream_xdc(Board::Au);
    set_project_bitstream_xdc(&alp_path, Board::Au, &defaults).unwrap();
    let saved_default = std::fs::read_to_string(&alp_path).unwrap();
    assert!(!saved_default.contains("bitstreamXdc"), "{saved_default}");
    assert!(saved_default.contains("\"V1.3\""), "{saved_default}");

    // Saving custom XDC writes bitstreamXdc and bumps to V1.4.
    let custom = "set_property BITSTREAM.GENERAL.COMPRESS FALSE [current_design]\n";
    set_project_bitstream_xdc(&alp_path, Board::Au, custom).unwrap();
    let saved_custom = std::fs::read_to_string(&alp_path).unwrap();
    assert!(saved_custom.contains("\"V1.4\""), "{saved_custom}");
    assert!(saved_custom.contains("\"bitstreamXdc\""), "{saved_custom}");
    assert!(
        saved_custom.contains("BITSTREAM.GENERAL.COMPRESS FALSE"),
        "{saved_custom}"
    );

    // Loading V1.4 restores the custom XDC with zero project errors.
    let mut workspace = Workspace::new();
    let info = workspace.load_project(&alp_path, &saved_custom, &ComponentLibrary::default());
    assert_eq!(info.bitstream_xdc.as_deref(), Some(custom));
    assert_eq!(workspace.effective_bitstream_xdc().as_deref(), Some(custom));
    let diagnostics = workspace.diagnostics();
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Severity::Error),
        "{diagnostics:#?}"
    );

    // Clearing to empty string is also persisted so users can remove all injected constraints.
    set_project_bitstream_xdc(&alp_path, Board::Au, "").unwrap();
    let saved_empty = std::fs::read_to_string(&alp_path).unwrap();
    assert!(
        saved_empty.contains("\"bitstreamXdc\": \"\""),
        "{saved_empty}"
    );

    // Resetting back to defaults removes bitstreamXdc.
    set_project_bitstream_xdc(&alp_path, Board::Au, &defaults).unwrap();
    let saved_reset = std::fs::read_to_string(&alp_path).unwrap();
    assert!(!saved_reset.contains("bitstreamXdc"), "{saved_reset}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sv_testbench_suppresses_variable_initializer_warning_while_design_source_keeps_it() {
    let mut workspace = Workspace::new();
    let design_file = workspace
        .upsert_file(
            "source/design.sv",
            "module design_mod(output logic y);\n    logic a = 1'b0;\n    assign y = a;\nendmodule\n",
            FileRole::Source,
        )
        .unwrap();
    let tb_file = workspace
        .upsert_file(
            "tests/design_tb.sv",
            "module design_tb;\n    logic clk = 1'b0;\n    initial begin\n        #5 clk = 1'b1;\n        $finish;\n    end\nendmodule\n",
            FileRole::Test,
        )
        .unwrap();

    let diagnostics = workspace.diagnostics();
    assert!(
        diagnostics
            .iter()
            .any(|d| d.file == design_file && d.code == "variable-initializer"),
        "expected variable-initializer warning on synthesis source: {diagnostics:#?}"
    );
    assert!(
        diagnostics
            .iter()
            .all(|d| !(d.file == tb_file && d.code == "variable-initializer")),
        "did not expect variable-initializer warning on SV testbench: {diagnostics:#?}"
    );
}
