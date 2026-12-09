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
fn target_interface_rejects_bad_parameter_requests() {
    let (db, project) = project("module counter #(SIZE: SIZE >= 8d2) (input data[SIZE]) {}\n");

    let missing = target_interface(&db, project, "counter", &[]).unwrap_err();
    assert!(
        missing
            .iter()
            .any(|error| error.contains("Missing required parameter 'SIZE'"))
    );

    let constrained =
        target_interface(&db, project, "counter", &[("SIZE".to_owned(), bits(1))]).unwrap_err();
    assert!(
        constrained
            .iter()
            .any(|error| error.contains("does not satisfy its constraint"))
    );

    let unknown =
        target_interface(&db, project, "counter", &[("NOPE".to_owned(), bits(4))]).unwrap_err();
    assert!(
        unknown
            .iter()
            .any(|error| error.contains("Unknown parameter 'NOPE'"))
    );
}
