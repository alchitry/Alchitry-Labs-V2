use alchitry_diagnostics::FileId;
use lucid_analysis::{AnalysisDatabase, Project, SourceFile, top_interface};
use std::path::PathBuf;

#[test]
fn top_interface_uses_default_parameters_and_preserves_port_ranges() {
    let db = AnalysisDatabase::default();
    let source = SourceFile::new(
        &db,
        FileId(3),
        PathBuf::from("src/top.luc"),
        "module top #(WIDTH = 4) (input data[2][WIDTH], output ready) {}".to_owned(),
    );
    let project = Project::new(
        &db,
        vec![source],
        Vec::new(),
        Vec::new(),
        Some("top".to_owned()),
    );

    let interface = top_interface(&db, project).unwrap();
    assert_eq!(interface.interface.name, "top");
    assert_eq!(interface.interface.ports[0].name, "data");
    assert_eq!(
        interface.interface.ports[0].width,
        lucid_analysis::value::Width::Array(2, Box::new(lucid_analysis::value::Width::Bits(4)))
    );
    assert_eq!(interface.port_ranges.len(), 2);
    assert!(
        interface
            .port_ranges
            .iter()
            .all(|(_, file, range)| *file == FileId(3) && !range.is_empty())
    );
}

#[test]
fn top_interface_exports_global_struct_member_widths() {
    let db = AnalysisDatabase::default();
    let source = SourceFile::new(
        &db,
        FileId(4),
        PathBuf::from("src/struct_top.luc"),
        "global Bus { struct request { data[8], ready } }\nmodule top (input bus<Bus.request>) {}"
            .to_owned(),
    );
    let project = Project::new(
        &db,
        vec![source],
        Vec::new(),
        Vec::new(),
        Some("top".to_owned()),
    );

    let interface = top_interface(&db, project).unwrap();
    assert_eq!(interface.structs.len(), 1);
    assert_eq!(interface.structs[0].members[0].name, "data");
    assert_eq!(
        interface.structs[0].members[0].width,
        lucid_analysis::value::Width::Bits(8)
    );
    assert_eq!(interface.structs[0].members[1].name, "ready");
}

#[test]
fn top_interface_returns_none_when_top_is_unset_or_unknown() {
    let db = AnalysisDatabase::default();
    let source = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("src/top.luc"),
        "module top () {}".to_owned(),
    );

    let unset = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);
    assert!(top_interface(&db, unset).is_none());

    let unknown = Project::new(
        &db,
        vec![source],
        Vec::new(),
        Vec::new(),
        Some("missing".to_owned()),
    );
    assert!(top_interface(&db, unknown).is_none());
}

#[test]
fn top_interface_supports_external_top_with_empty_port_ranges() {
    use lucid_analysis::{Direction, ExternalModule, ModuleInterface, PortInfo};

    let db = AnalysisDatabase::default();
    let external = ExternalModule::new(
        &db,
        ModuleInterface {
            name: "ext_top".to_owned(),
            params: Vec::new(),
            ports: vec![PortInfo {
                name: "clk".to_owned(),
                direction: Direction::Input,
                signed: false,
                width: lucid_analysis::value::Width::Bits(1),
                sv_dims: None,
                sv_unpacked_dims: Vec::new(),
                sv_dims_default_only: false,
            }],
        },
        None,
    );
    let project = Project::new(
        &db,
        Vec::new(),
        Vec::new(),
        vec![external],
        Some("ext_top".to_owned()),
    );

    let interface = top_interface(&db, project).unwrap();
    assert_eq!(interface.interface.name, "ext_top");
    assert_eq!(interface.interface.ports.len(), 1);
    assert!(interface.port_ranges.is_empty());
}
