use std::path::PathBuf;

use alchitry_boards::{BOARDS, Board, FpgaFamily};
use alchitry_library::{
    ComponentLibrary, ComponentOrigin, create_project, list_templates, mig_project,
    resolve_board_names, validate_project_name,
};

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("alchitry-library-test-{}-{id}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn embedded_components_include_lucid_verilog_and_constraint_sources() {
    let library = ComponentLibrary::default();
    let components = library.list();
    assert!(
        components.len() >= 60,
        "found {} embedded components",
        components.len()
    );
    assert!(
        components
            .iter()
            .any(|component| component.path.ends_with(".luc"))
    );
    assert!(
        components
            .iter()
            .any(|component| component.path.ends_with(".v"))
    );
    assert!(
        components
            .iter()
            .any(|component| component.path == "alchitry-component:/Constraints/alchitry.acf")
    );
}

#[test]
fn metadata_is_read_and_library_header_is_stripped_from_component_text() {
    let library = ComponentLibrary::default();
    let component = library.find("resetConditioner.luc").unwrap();
    assert_eq!(component.name, "Reset Conditioner");
    assert!(component.description.contains("asynchronous reset"));
    assert_eq!(component.origin, ComponentOrigin::Builtin);
    assert!(!component.text.contains("\"name\""));
    assert!(!component.text.contains("**/"));
    assert!(component.text.starts_with("/****"));
    assert!(component.text.contains("module reset_conditioner"));
}

#[test]
fn all_builtin_component_descriptions_and_names_are_read() {
    let library = ComponentLibrary::default();
    let components = library.list();
    let missing_descriptions = components
        .iter()
        .filter(|component| component.description.trim().is_empty())
        .map(|component| component.path.as_str())
        .collect::<Vec<_>>();
    assert!(
        missing_descriptions.is_empty(),
        "components without descriptions: {missing_descriptions:?}"
    );

    let fifo = library.find("Memory/fifo.luc").unwrap();
    assert_eq!(fifo.name, "Synchronous FIFO");
}

#[test]
fn component_board_compatibility_resolves_scopes_and_defaults_to_all_boards() {
    let library = ComponentLibrary::default();
    let xilinx_probe = library.find("Internal/xilinx_probe.luc").unwrap();
    assert!(xilinx_probe.supports_board(Board::Au));
    assert!(!xilinx_probe.supports_board(Board::Cu));

    let fifo = library.find("Memory/fifo.luc").unwrap();
    assert!(BOARDS.into_iter().all(|board| fifo.supports_board(board)));

    assert_eq!(
        resolve_board_names(&["V2".to_owned(), "Alchitry Cu".to_owned()]),
        vec![
            Board::AuV2T35,
            Board::AuV2T50,
            Board::CuV2,
            Board::PtV2T100,
            Board::PtV2T200,
            Board::Cu,
        ]
    );
    assert!(resolve_board_names(&["not-a-board".to_owned()]).is_empty());
}

#[test]
fn mig_projects_exist_for_artix_boards_but_not_cu() {
    for board in BOARDS
        .into_iter()
        .filter(|board| board.family() == FpgaFamily::Artix7)
    {
        assert!(
            mig_project(board)
                .is_some_and(|project| project.contains("<ModuleName>mig_7series_0</ModuleName>")),
            "missing MIG project for {board}"
        );
    }
    assert!(mig_project(Board::Cu).is_none());
    assert!(mig_project(Board::CuV2).is_none());
}

#[test]
fn catalog_resolves_direct_and_transitive_component_dependencies() {
    let catalog = ComponentLibrary::default().catalog();
    let component = |path: &str| {
        catalog
            .iter()
            .find(|entry| entry.file == path)
            .unwrap_or_else(|| panic!("missing catalog component {path}"))
    };

    let ddr_arbiter = component("Memory/ddr_arbiter.luc");
    assert!(
        ddr_arbiter
            .dependencies
            .contains(&"Memory/fifo.luc".to_owned())
    );
    assert!(!ddr_arbiter.dependencies.contains(&ddr_arbiter.file));

    let tmds_decoder = component("Video/TMDS/tmds_decoder.luc");
    assert!(
        tmds_decoder
            .dependencies
            .contains(&"Video/DVI/dvi_globals.luc".to_owned())
    );
    assert!(
        component("Pulses/edge_detector.luc")
            .dependencies
            .is_empty()
    );

    assert!(
        catalog
            .iter()
            .all(|entry| { !entry.dependencies.contains(&entry.file) })
    );
}

#[test]
fn builtins_take_precedence_and_filename_camel_case_is_normalized() {
    let user = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test_data/user_components");
    let library = ComponentLibrary::new([user]);
    let builtin = library.find("resetConditioner").unwrap();
    assert_eq!(builtin.origin, ComponentOrigin::Builtin);

    let custom = library.find("customComponent.luc").unwrap();
    assert_eq!(custom.name, "External Custom Component");
    assert_eq!(
        custom.origin,
        ComponentOrigin::Directory(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test_data/user_components")
        )
    );
    assert!(!custom.text.starts_with("/**"));
    assert!(custom.text.starts_with("module custom_component"));
}

#[test]
fn component_lookup_rejects_parent_directory_traversal() {
    assert!(
        ComponentLibrary::default()
            .find("../resetConditioner.luc")
            .is_none()
    );
}

#[test]
fn primitive_stubs_are_family_scoped_and_separate_from_components() {
    let library = ComponentLibrary::default();
    let xilinx = library.primitive_stubs(Some(FpgaFamily::Artix7));
    let ice40 = library.primitive_stubs(Some(FpgaFamily::Ice40));
    let all = library.primitive_stubs(None);

    assert_eq!(xilinx.len(), 1);
    assert_eq!(ice40.len(), 1);
    assert_eq!(all.len(), 2);
    assert!(
        xilinx[0]
            .path
            .ends_with("/primitives/xilinx_7series/stubs.v")
    );
    assert!(ice40[0].path.ends_with("/primitives/ice40/stubs.v"));
    assert!(xilinx[0].text.contains("module OBUFDS"));
    assert!(ice40[0].text.contains("module SB_IO"));
    assert!(library.list().iter().all(|component| {
        !component.path.contains("/primitives/") && !component.path.contains("/_stubs/")
    }));
    assert_eq!(
        library
            .find("alchitry-component:/primitives/xilinx_7series/stubs.v")
            .unwrap(),
        xilinx[0]
    );
    assert_eq!(
        library
            .find("alchitry-component:/primitives/ice40/stubs.v")
            .unwrap(),
        ice40[0]
    );
}

#[cfg(feature = "sim-models")]
#[test]
fn primitive_models_are_compressed_embedded_and_dependency_closed() {
    let library = ComponentLibrary::default();
    let models = library.primitive_models(Some(FpgaFamily::Artix7), &["OBUFDS".to_owned()]);
    assert!(
        models
            .iter()
            .any(|(name, text)| { name == "OBUFDS.v" && text.contains("module OBUFDS") })
    );
    assert!(models.iter().any(|(name, _)| name == "glbl.v"));
    assert!(
        library
            .primitive_model(FpgaFamily::Artix7, "OBUFDS")
            .is_some()
    );

    let ice40 = library.primitive_models(Some(FpgaFamily::Ice40), &["SB_IO".to_owned()]);
    assert_eq!(ice40.len(), 1);
    assert_eq!(ice40[0].0, "cells_sim.v");
    assert!(ice40[0].1.contains("module SB_IO"));
}

#[test]
fn bundled_templates_report_metadata_and_materialize_compatible_projects() {
    let templates = list_templates().unwrap();
    assert!(!templates.is_empty());
    assert!(
        templates
            .iter()
            .all(|template| !template.compatible_boards.is_empty())
    );
    let template = templates
        .iter()
        .find(|template| template.id.contains("Base Project"))
        .unwrap_or(&templates[0]);
    let board = template.compatible_boards[0];
    let temp = TestDirectory::new();
    let destination = temp.0.join("Created Project");
    let project_path =
        create_project(&template.id, "Created Project", board, &destination).unwrap();

    assert_eq!(project_path, destination.join("Created Project.alp"));
    assert!(project_path.is_file());
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&project_path).unwrap()).unwrap();
    let project = json.get("project").unwrap();
    assert_eq!(project["projectName"], "Created Project");
    assert_eq!(project["board"], board.name());
    assert_eq!(json.get("template"), None);

    let files = project["sourceFiles"].as_array().unwrap();
    assert!(!files.is_empty());
    assert!(files.iter().any(|reference| {
        reference
            .pointer("/file/type")
            .and_then(serde_json::Value::as_str)
            == Some("Component")
    }));
    let mut disk_paths = Vec::new();
    collect_disk_paths(project, &mut disk_paths);
    assert!(!disk_paths.is_empty());
    for path in disk_paths {
        assert!(!PathBuf::from(&path).is_absolute());
        assert!(
            destination.join(&path).is_file(),
            "missing materialized asset {path}"
        );
    }
    assert!(!destination.join("__pycache__").exists());
}

fn collect_disk_paths(value: &serde_json::Value, output: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(object) => {
            if !object
                .get("type")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|kind| kind != "DiskFile")
                && let Some(path) = object.get("path").and_then(serde_json::Value::as_str)
            {
                output.push(path.to_owned());
            }
            for value in object.values() {
                collect_disk_paths(value, output);
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                collect_disk_paths(value, output);
            }
        }
        _ => {}
    }
}

#[test]
fn template_creation_rejects_incompatible_boards_names_and_existing_destinations() {
    let templates = list_templates().unwrap();
    let template = templates
        .iter()
        .find(|template| !template.compatible_boards.contains(&Board::PtV2T100))
        .unwrap();
    let temp = TestDirectory::new();
    let destination = temp.0.join("Existing Project");
    assert!(validate_project_name("CON").is_err());
    assert!(validate_project_name("trailing.").is_err());
    assert!(create_project(&template.id, "Invalid/Name", Board::Au, &destination).is_err());
    assert!(create_project(&template.id, "Wrong Board", Board::PtV2T100, &destination).is_err());
    std::fs::create_dir(&destination).unwrap();
    assert!(
        create_project(
            &template.id,
            "Existing Project",
            template.compatible_boards[0],
            &destination,
        )
        .is_err()
    );
    assert_eq!(std::fs::read_dir(&destination).unwrap().count(), 0);
}

#[test]
fn template_embedding_and_materialization_exclude_python_cache_files() {
    let template = list_templates()
        .unwrap()
        .into_iter()
        .find(|template| template.id.contains("Io V2 Demo"))
        .unwrap();
    let temp = TestDirectory::new();
    let destination = temp.0.join("IO Demo");
    create_project(
        &template.id,
        "IO Demo",
        template.compatible_boards[0],
        &destination,
    )
    .unwrap();

    assert!(destination.join("tests/test_counter.py").is_file());
    assert!(!destination.join("tests/__pycache__").exists());
    let cache_file = destination.join("tests/__pycache__/test_counter.cpython-311.pyc");
    assert!(!cache_file.exists());
}

#[test]
fn user_library_with_components_subdir_merges_into_catalog_and_resolves_dependencies() {
    let temp = TestDirectory::new();
    let user_lib = temp.0.join("my_library");
    std::fs::create_dir_all(user_lib.join("components/Custom")).unwrap();
    std::fs::create_dir_all(user_lib.join("components/Conditioning")).unwrap();
    std::fs::create_dir_all(user_lib.join("projects/Ignored")).unwrap();

    // User component depending on a built-in component.
    std::fs::write(
        user_lib.join("components/Custom/user_counter.luc"),
        "/**\n\"name\": \"User Counter\",\n\"description\": \"Counts pulses using built-in reset conditioner.\"\n**/\nmodule user_counter (input clk, input rst, output out) {\n    reset_conditioner rc (.clk(clk), .in(rst))\n    always { out = rc.out }\n}\n",
    )
    .unwrap();
    // Duplicate relative path matching a built-in should not create a duplicate catalog entry.
    std::fs::write(
        user_lib.join("components/Conditioning/reset_conditioner.luc"),
        "module reset_conditioner () { always {} }\n",
    )
    .unwrap();
    // Non-component file under projects/ must be ignored when components/ exists.
    std::fs::write(
        user_lib.join("projects/Ignored/alchitry_top.luc"),
        "module alchitry_top () { always {} }\n",
    )
    .unwrap();

    let library = ComponentLibrary::new([user_lib.clone()]);
    assert_eq!(
        library.component_directories(),
        vec![user_lib.join("components")]
    );

    let catalog = library.catalog();
    let user_entry = catalog
        .iter()
        .find(|entry| entry.file == "Custom/user_counter.luc")
        .expect("user component should appear in catalog");
    assert!(user_entry.is_user());
    assert_eq!(user_entry.categories, vec!["Custom"]);
    assert_eq!(user_entry.component.name, "User Counter");
    assert!(
        user_entry
            .dependencies
            .contains(&"Conditioning/reset_conditioner.luc".to_owned())
    );

    // Built-in takes precedence and is not duplicated.
    let reset_entries: Vec<_> = catalog
        .iter()
        .filter(|entry| entry.file == "Conditioning/reset_conditioner.luc")
        .collect();
    assert_eq!(reset_entries.len(), 1);
    assert!(!reset_entries[0].is_user());

    // Projects folder is not scanned as components.
    assert!(catalog.iter().all(|entry| !entry.file.contains("Ignored")));

    let found = library.find("Custom/user_counter.luc").unwrap();
    assert_eq!(
        found.origin,
        ComponentOrigin::Directory(user_lib.join("components"))
    );
}
