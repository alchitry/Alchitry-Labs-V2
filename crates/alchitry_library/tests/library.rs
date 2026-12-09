use std::path::PathBuf;

use alchitry_boards::FpgaFamily;
use alchitry_library::{ComponentLibrary, ComponentOrigin};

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
fn metadata_is_read_without_modifying_component_text() {
    let library = ComponentLibrary::default();
    let component = library.find("resetConditioner.luc").unwrap();
    assert_eq!(component.name, "Reset Conditioner");
    assert!(component.description.contains("asynchronous reset"));
    assert_eq!(component.origin, ComponentOrigin::Builtin);
    assert!(component.text.starts_with("/**"));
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
    assert!(custom.text.starts_with("/**"));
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
