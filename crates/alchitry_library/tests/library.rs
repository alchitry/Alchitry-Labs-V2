use std::path::PathBuf;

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
