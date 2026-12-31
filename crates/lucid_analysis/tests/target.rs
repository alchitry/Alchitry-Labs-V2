use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use lucid_analysis::value::{BitList, Value};
use lucid_analysis::{AnalysisDatabase, Project, SourceFile, target_interface};
use num_bigint::BigInt;

fn bits(value: u32) -> Value {
    Value::Bits(BitList::from_bigint(&BigInt::from(value), 32, false))
}

fn project(source: &str) -> (AnalysisDatabase, Project) {
    let db = AnalysisDatabase::default();
    let file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("target.luc"),
        source.to_owned(),
    );
    let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);
    (db, project)
}

#[test]
fn target_interface_applies_parameter_overrides_to_port_shapes() {
    let (db, project) = project(
        "module counter #(SIZE = 8d4, DEPTH = SIZE + 1) (input data[SIZE], output value[SIZE], output depth[DEPTH]) {}\n",
    );

    let (interface, _) = target_interface(&db, project, "counter", &[("SIZE".to_owned(), bits(7))])
        .expect("valid target parameters");

    assert_eq!(interface.name, "counter");
    assert_eq!(
        interface.ports[0].width,
        lucid_analysis::value::Width::Bits(7)
    );
    assert_eq!(
        interface.ports[1].width,
        lucid_analysis::value::Width::Bits(7)
    );
    assert_eq!(
        interface.ports[2].width,
        lucid_analysis::value::Width::Bits(8)
    );
}

#[test]
fn target_interface_rejects_missing_required_parameter() {
    let (db, project) = project("module counter #(SIZE: SIZE >= 8d2) (input data[SIZE]) {}\n");

    let missing = target_interface(&db, project, "counter", &[]).unwrap_err();
    assert!(
        missing
            .iter()
            .any(|error| error.contains("Missing required parameter 'SIZE'")),
        "{missing:#?}"
    );
}

#[test]
fn target_interface_rejects_constraint_violation() {
    let (db, project) = project("module counter #(SIZE: SIZE >= 8d2) (input data[SIZE]) {}\n");

    let constrained =
        target_interface(&db, project, "counter", &[("SIZE".to_owned(), bits(1))]).unwrap_err();
    assert!(
        constrained
            .iter()
            .any(|error| error.contains("does not satisfy its constraint")),
        "{constrained:#?}"
    );
}

#[test]
fn target_interface_rejects_unknown_parameter() {
    let (db, project) = project("module counter #(SIZE = 8d4) (input data[SIZE]) {}\n");

    let unknown =
        target_interface(&db, project, "counter", &[("NOPE".to_owned(), bits(4))]).unwrap_err();
    assert!(
        unknown
            .iter()
            .any(|error| error.contains("Unknown parameter 'NOPE'")),
        "{unknown:#?}"
    );
}

#[test]
fn target_interface_rejects_unknown_module() {
    let (db, project) = project("module counter () {}\n");
    let errors = target_interface(&db, project, "missing", &[]).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("Unknown target module 'missing'")),
        "{errors:#?}"
    );
}

#[test]
fn target_interface_rejects_non_integer_and_duplicate_overrides() {
    let (db, project) = project("module counter #(SIZE = 8d4) (input data[SIZE]) {}\n");
    let non_int = Value::Array(vec![bits(1), bits(2)]);
    let errors = target_interface(
        &db,
        project,
        "counter",
        &[("SIZE".to_owned(), non_int), ("SIZE".to_owned(), bits(4))],
    )
    .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("must be an integer")),
        "{errors:#?}"
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("specified more than once")),
        "{errors:#?}"
    );
}

#[test]
fn target_interface_supports_external_modules() {
    use lucid_analysis::{Direction, ExternalModule, ModuleInterface, ParamInfo, PortInfo};

    let db = AnalysisDatabase::default();
    let external = ExternalModule::new(
        &db,
        ModuleInterface {
            name: "ext_core".to_owned(),
            params: vec![ParamInfo {
                name: "DEPTH".to_owned(),
                default: Some(bits(8)),
                has_default: true,
                has_constraint: false,
            }],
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
    let project = Project::new(&db, Vec::new(), Vec::new(), vec![external], None);
    let (interface, structs) = target_interface(&db, project, "ext_core", &[]).unwrap();
    assert_eq!(interface.name, "ext_core");
    assert_eq!(interface.ports.len(), 1);
    assert!(structs.is_empty());
}
