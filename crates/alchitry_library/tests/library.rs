use std::{error::Error as _, io, path::PathBuf};

use alchitry_boards::{BOARDS, Board, FpgaFamily};
use alchitry_library::{
    ComponentLibrary, ComponentOrigin, ComponentSource, TemplateError, create_project,
    list_templates, mig_project, resolve_board_names, validate_project_name,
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
fn component_supports_board_filters_by_supported_boards_and_defaults_to_all() {
    let library = ComponentLibrary::default();
    let bscane2 = library.find("Primitives/bscane2.v").unwrap();
    assert!(bscane2.supports_board(Board::Au));
    assert!(!bscane2.supports_board(Board::Cu));

    let dbg_jtag = library.find("Debug/dbg_transport_jtag.luc").unwrap();
    assert!(dbg_jtag.supports_board(Board::Au));
    assert!(dbg_jtag.supports_board(Board::PtV2T200));
    assert!(!dbg_jtag.supports_board(Board::Cu));

    for portable_dbg in [
        "Debug/dbg_defs.luc",
        "Debug/dbg_reg_bank.luc",
        "Debug/dbg_trigger_basic.luc",
        "Debug/dbg_compactor.luc",
        "Debug/dbg_packer_pow2.luc",
        "Debug/dbg_sub_byte_packer.luc",
        "Debug/dbg_word_rle.luc",
        "Debug/dbg_rle_coalescer.luc",
        "Debug/dbg_delta_rle.luc",
        "Debug/dbg_byte_packer.luc",
        "Debug/dbg_mem_ctrl.luc",
        "Debug/dbg_proto_slave.luc",
        "Debug/dbg_transport_spi.luc",
    ] {
        let comp = library
            .find(portable_dbg)
            .unwrap_or_else(|| panic!("missing component {portable_dbg}"));
        assert!(
            BOARDS.into_iter().all(|board| comp.supports_board(board)),
            "{portable_dbg} should support all boards"
        );
        assert!(
            comp.internal,
            "{portable_dbg} should be marked internal so it is hidden from Component Library"
        );
    }

    assert!(dbg_jtag.internal);
    assert!(
        library
            .find("Debug/dbg_jtag_tap_bridge.luc")
            .unwrap()
            .internal
    );

    let fifo = library.find("Memory/fifo.luc").unwrap();
    assert!(!fifo.internal);
    assert!(BOARDS.into_iter().all(|board| fifo.supports_board(board)));
}

#[test]
fn resolve_board_names_expands_scopes_and_ignores_unknown_names() {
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
    assert_eq!(resolve_board_names(&["all".to_owned()]), BOARDS.to_vec());
    assert_eq!(
        resolve_board_names(&["v1".to_owned()]),
        vec![Board::Au, Board::AuPlus, Board::Cu]
    );
    assert_eq!(
        resolve_board_names(&["xilinx".to_owned()]),
        vec![
            Board::Au,
            Board::AuPlus,
            Board::AuV2T35,
            Board::AuV2T50,
            Board::PtV2T100,
            Board::PtV2T200,
        ]
    );
    assert_eq!(
        resolve_board_names(&["auv2".to_owned(), "AuV2-35T".to_owned()]),
        vec![Board::AuV2T35, Board::AuV2T50]
    );
    assert_eq!(
        resolve_board_names(&["PTV2".to_owned(), "ptv2".to_owned()]),
        vec![Board::PtV2T100, Board::PtV2T200]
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
        component("Constraints/alchitry.acf")
            .dependencies
            .is_empty()
    );

    assert!(
        catalog
            .iter()
            .all(|entry| !entry.dependencies.contains(&entry.file))
    );
}

#[test]
fn catalog_resolves_multihop_cyclic_verilog_and_root_level_user_components() {
    let temp = TestDirectory::new();
    std::fs::write(
        temp.0.join("leaf.luc"),
        "module leaf (input clk, output y) { always { y = clk } }\n",
    )
    .unwrap();
    std::fs::write(
        temp.0.join("mid.luc"),
        "module mid (input clk, output y) {\n    leaf l (.clk(clk))\n    always { y = l.y }\n}\n",
    )
    .unwrap();
    std::fs::write(
        temp.0.join("top_chain.luc"),
        "module top_chain (input clk, output y) {\n    mid m (.clk(clk))\n    always { y = m.y }\n}\n",
    )
    .unwrap();
    std::fs::write(
        temp.0.join("cycle_a.luc"),
        "module cycle_a (input clk) {\n    cycle_b b (.clk(clk))\n    always {}\n}\n",
    )
    .unwrap();
    std::fs::write(
        temp.0.join("cycle_b.luc"),
        "module cycle_b (input clk) {\n    cycle_a a (.clk(clk))\n    always {}\n}\n",
    )
    .unwrap();
    std::fs::write(
        temp.0.join("verilog_leaf.v"),
        "module verilog_leaf(input a, output b); assign b = a; endmodule\n",
    )
    .unwrap();
    std::fs::write(
        temp.0.join("sv_wrapper.sv"),
        "module sv_wrapper(input a, output b); verilog_leaf u0(.a(a), .b(b)); endmodule\n",
    )
    .unwrap();
    std::fs::write(temp.0.join("pins.acf"), "pin clk A2 STANDARD(LVCMOS33)\n").unwrap();

    let library = ComponentLibrary::from_sources(vec![ComponentSource::Directory(temp.0.clone())]);
    let catalog = library.catalog();
    let entry = |file: &str| {
        catalog
            .iter()
            .find(|item| item.file == file)
            .unwrap_or_else(|| panic!("missing catalog entry {file}"))
    };

    // Root-level user component has empty categories and resolves multi-hop A -> B -> C.
    let top_chain = entry("top_chain.luc");
    assert!(top_chain.categories.is_empty());
    assert!(top_chain.is_user());
    assert_eq!(
        top_chain.dependencies,
        vec!["leaf.luc".to_owned(), "mid.luc".to_owned()]
    );

    // Cyclic dependencies terminate cleanly and exclude self.
    assert_eq!(
        entry("cycle_a.luc").dependencies,
        vec!["cycle_b.luc".to_owned()]
    );
    assert_eq!(
        entry("cycle_b.luc").dependencies,
        vec!["cycle_a.luc".to_owned()]
    );

    // SystemVerilog wrapper picks up Verilog leaf dependency.
    assert_eq!(
        entry("sv_wrapper.sv").dependencies,
        vec!["verilog_leaf.v".to_owned()]
    );

    // ACF constraint file has no module dependencies.
    assert!(entry("pins.acf").dependencies.is_empty());
}

#[test]
fn find_prefers_builtin_component_over_user_directory() {
    let user = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test_data/user_components");
    let library = ComponentLibrary::new([user]);
    let builtin = library.find("resetConditioner").unwrap();
    assert_eq!(builtin.origin, ComponentOrigin::Builtin);
}

#[test]
fn find_resolves_user_component_with_camel_case_normalization() {
    let user = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test_data/user_components");
    let library = ComponentLibrary::new([user.clone()]);

    let custom = library.find("customComponent.luc").unwrap();
    assert_eq!(custom.name, "External Custom Component");
    assert_eq!(custom.origin, ComponentOrigin::Directory(user));
    assert!(!custom.text.starts_with("/**"));
    assert!(custom.text.starts_with("module custom_component"));
}

#[test]
fn from_sources_supports_multiple_directories_and_skips_hidden_and_unsupported_files() {
    let dir_a = TestDirectory::new();
    let dir_b = TestDirectory::new();

    std::fs::write(
        dir_a.0.join("shared_comp.luc"),
        "module shared_a () { always {} }\n",
    )
    .unwrap();
    std::fs::write(
        dir_a.0.join(".hidden.luc"),
        "module hidden () { always {} }\n",
    )
    .unwrap();
    std::fs::write(dir_a.0.join("notes.txt"), "not a component\n").unwrap();
    std::fs::create_dir(dir_a.0.join(".secret_dir")).unwrap();
    std::fs::write(
        dir_a.0.join(".secret_dir/inside.luc"),
        "module inside () { always {} }\n",
    )
    .unwrap();

    std::fs::write(
        dir_b.0.join("shared_comp.luc"),
        "module shared_b () { always {} }\n",
    )
    .unwrap();
    std::fs::write(
        dir_b.0.join("only_in_b.luc"),
        "module only_in_b () { always {} }\n",
    )
    .unwrap();

    let sources = vec![
        ComponentSource::Directory(dir_a.0.clone()),
        ComponentSource::Directory(dir_b.0.clone()),
    ];
    let library = ComponentLibrary::from_sources(sources.clone());
    assert_eq!(library.sources(), sources.as_slice());

    // First directory wins on name collision; second directory still contributes unique components.
    let shared = library.find("shared_comp.luc").unwrap();
    assert_eq!(shared.origin, ComponentOrigin::Directory(dir_a.0.clone()));
    assert!(shared.text.contains("shared_a"));

    let only_b = library.find("only_in_b.luc").unwrap();
    assert_eq!(only_b.origin, ComponentOrigin::Directory(dir_b.0.clone()));

    let listed = library.list();
    assert!(listed.iter().all(|c| !c.path.contains(".hidden")));
    assert!(listed.iter().all(|c| !c.path.contains(".secret_dir")));
    assert!(listed.iter().all(|c| !c.path.ends_with(".txt")));
    assert_eq!(listed.len(), 3);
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
fn primitive_stubs_filter_by_fpga_family() {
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
}

#[test]
fn component_list_excludes_primitive_stubs() {
    let library = ComponentLibrary::default();
    assert!(library.list().iter().all(|component| {
        !component.path.contains("/primitives/") && !component.path.contains("/_stubs/")
    }));
}

#[test]
fn find_resolves_primitive_stub_paths() {
    let library = ComponentLibrary::default();
    let xilinx = library.primitive_stubs(Some(FpgaFamily::Artix7));
    let ice40 = library.primitive_stubs(Some(FpgaFamily::Ice40));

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
fn xilinx_primitive_models_decompress_and_include_glbl() {
    let library = ComponentLibrary::default();
    let models = library.primitive_models(Some(FpgaFamily::Artix7), &["OBUFDS".to_owned()]);
    assert!(
        models
            .iter()
            .any(|(name, text)| name == "OBUFDS.v" && text.contains("module OBUFDS"))
    );
    assert!(models.iter().any(|(name, _)| name == "glbl.v"));
    assert!(
        library
            .primitive_model(FpgaFamily::Artix7, "OBUFDS")
            .is_some()
    );
    assert_eq!(
        library.primitive_model(FpgaFamily::Artix7, "NO_SUCH_PRIM"),
        None
    );
}

#[cfg(feature = "sim-models")]
#[test]
fn ice40_primitive_models_return_cells_sim() {
    let library = ComponentLibrary::default();
    let ice40 = library.primitive_models(Some(FpgaFamily::Ice40), &["SB_IO".to_owned()]);
    assert_eq!(ice40.len(), 1);
    assert_eq!(ice40[0].0, "cells_sim.v");
    assert!(ice40[0].1.contains("module SB_IO"));

    assert!(
        library
            .primitive_model(FpgaFamily::Ice40, "SB_IO")
            .is_some()
    );
    assert_eq!(library.primitive_model(FpgaFamily::Ice40, "OBUFDS"), None);
    assert!(
        library
            .primitive_models(Some(FpgaFamily::Ice40), &[])
            .is_empty()
    );
}

#[cfg(feature = "sim-models")]
#[test]
fn primitive_models_infers_family_when_none() {
    let library = ComponentLibrary::default();
    let mixed = library.primitive_models(None, &["OBUFDS".to_owned(), "SB_IO".to_owned()]);
    assert!(mixed.iter().any(|(name, _)| name == "OBUFDS.v"));
    assert!(mixed.iter().any(|(name, _)| name == "glbl.v"));
    assert!(mixed.iter().any(|(name, _)| name == "cells_sim.v"));
    assert!(
        library
            .primitive_models(None, &["NO_SUCH_PRIM".to_owned()])
            .is_empty()
    );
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
    // Verify sort order: priority, then name, then id.
    assert!(templates.windows(2).all(|pair| {
        (pair[0].priority, &pair[0].name, &pair[0].id)
            <= (pair[1].priority, &pair[1].name, &pair[1].id)
    }));
    // At least one bundled template requires MIG (e.g., DDR demos) and at least one does not.
    assert!(templates.iter().any(|template| !template.requires_mig));
    assert!(templates.iter().any(|template| template.requires_mig));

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
    assert_eq!(project["type"], "V1.4");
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
fn validate_project_name_rejects_invalid_and_reserved_names() {
    for valid in ["My Project", "demo_v2", "a.b", "console", "COM10"] {
        assert!(
            validate_project_name(valid).is_ok(),
            "expected {valid:?} to be valid"
        );
    }

    for invalid in [
        "",
        "   ",
        " leading",
        "trailing ",
        "trailing.",
        ".",
        "..",
        "bad/name",
        r"bad\name",
        "bad:name",
        "bad*name",
        "bad?name",
        "bad\"name",
        "bad<name",
        "bad>name",
        "bad|name",
        "bad\nname",
        "CON",
        "con.txt",
        "PRN",
        "AUX",
        "NUL",
        "COM1",
        "LPT9",
    ] {
        assert!(
            matches!(validate_project_name(invalid), Err(TemplateError::InvalidName(ref n)) if n == invalid),
            "expected InvalidName for {invalid:?}"
        );
    }
}

#[test]
fn create_project_rejects_incompatible_board() {
    let templates = list_templates().unwrap();
    let template = templates
        .iter()
        .find(|template| !template.compatible_boards.contains(&Board::PtV2T100))
        .unwrap();
    let temp = TestDirectory::new();
    let destination = temp.0.join("Wrong Board");

    let err =
        create_project(&template.id, "Wrong Board", Board::PtV2T100, &destination).unwrap_err();
    assert!(matches!(
        err,
        TemplateError::IncompatibleBoard {
            board: Board::PtV2T100,
            ..
        }
    ));
}

#[test]
fn create_project_rejects_existing_destination_without_modifying_it() {
    let templates = list_templates().unwrap();
    let template = &templates[0];
    let temp = TestDirectory::new();
    let destination = temp.0.join("Existing Project");
    std::fs::create_dir(&destination).unwrap();

    let err = create_project(
        &template.id,
        "Existing Project",
        template.compatible_boards[0],
        &destination,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        TemplateError::DestinationExists(ref path) if path == &destination
    ));
    assert_eq!(std::fs::read_dir(&destination).unwrap().count(), 0);
}

#[test]
fn create_project_reports_unknown_template_missing_parent_and_error_traits() {
    let temp = TestDirectory::new();
    let unknown = create_project(
        "no/such/template.alp",
        "Demo",
        Board::Au,
        temp.0.join("Demo"),
    )
    .unwrap_err();
    assert!(matches!(
        unknown,
        TemplateError::UnknownTemplate(ref id) if id == "no/such/template.alp"
    ));
    assert!(unknown.to_string().contains("no/such/template.alp"));
    assert!(unknown.source().is_none());

    let templates = list_templates().unwrap();
    let template = &templates[0];
    let missing_parent = temp.0.join("does_not_exist/Demo");
    let io_err = create_project(
        &template.id,
        "Demo",
        template.compatible_boards[0],
        &missing_parent,
    )
    .unwrap_err();
    assert!(matches!(
        io_err,
        TemplateError::Io(ref err) if err.kind() == io::ErrorKind::NotFound
    ));
    assert!(io_err.source().is_some());
    assert!(!io_err.to_string().is_empty());

    let invalid_tpl = TemplateError::InvalidTemplate {
        id: "broken.alp".to_owned(),
        message: "bad json".to_owned(),
    };
    assert!(invalid_tpl.to_string().contains("broken.alp"));
    assert!(invalid_tpl.to_string().contains("bad json"));
    assert!(invalid_tpl.source().is_none());

    let bad_name = TemplateError::InvalidName("CON".to_owned());
    assert!(bad_name.to_string().contains("CON"));
    assert!(bad_name.source().is_none());

    let bad_board = TemplateError::IncompatibleBoard {
        template: "Demo".to_owned(),
        board: Board::Cu,
    };
    assert!(bad_board.to_string().contains("Alchitry Cu"));
    assert!(bad_board.source().is_none());

    let exists = TemplateError::DestinationExists(PathBuf::from("/tmp/proj"));
    assert!(exists.to_string().contains("/tmp/proj"));
    assert!(exists.source().is_none());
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
}

#[test]
fn component_directories_prefers_nested_components_subdir() {
    let temp = TestDirectory::new();
    let user_lib = temp.0.join("my_library");
    std::fs::create_dir_all(user_lib.join("components/Custom")).unwrap();
    std::fs::create_dir_all(user_lib.join("projects/Ignored")).unwrap();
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
    assert!(
        library
            .catalog()
            .iter()
            .all(|entry| !entry.file.contains("Ignored"))
    );
}

#[test]
fn catalog_resolves_user_component_dependencies_on_builtins() {
    let temp = TestDirectory::new();
    let user_lib = temp.0.join("my_library");
    std::fs::create_dir_all(user_lib.join("components/Custom")).unwrap();
    std::fs::write(
        user_lib.join("components/Custom/user_counter.luc"),
        "/**\n\"name\": \"User Counter\",\n\"description\": \"Counts pulses using built-in reset conditioner.\"\n**/\nmodule user_counter (input clk, input rst, output out) {\n    reset_conditioner rc (.clk(clk), .in(rst))\n    always { out = rc.out }\n}\n",
    )
    .unwrap();

    let library = ComponentLibrary::new([user_lib.clone()]);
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

    let found = library.find("Custom/user_counter.luc").unwrap();
    assert_eq!(
        found.origin,
        ComponentOrigin::Directory(user_lib.join("components"))
    );
}

#[test]
fn catalog_deduplicates_user_component_shadowing_builtin() {
    let temp = TestDirectory::new();
    let user_lib = temp.0.join("my_library");
    std::fs::create_dir_all(user_lib.join("components/Conditioning")).unwrap();
    std::fs::write(
        user_lib.join("components/Conditioning/reset_conditioner.luc"),
        "module reset_conditioner () { always {} }\n",
    )
    .unwrap();

    let library = ComponentLibrary::new([user_lib]);
    let catalog = library.catalog();
    let reset_entries: Vec<_> = catalog
        .iter()
        .filter(|entry| entry.file == "Conditioning/reset_conditioner.luc")
        .collect();
    assert_eq!(reset_entries.len(), 1);
    assert!(!reset_entries[0].is_user());
}
