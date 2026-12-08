use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use lucid_analysis::{
    AnalysisDatabase, Direction, ExternalModule, ModuleInterface, PortInfo, Project, SourceFile,
    project_diagnostics,
};

fn check(source: &str) -> Vec<alchitry_diagnostics::Diagnostic> {
    let db = AnalysisDatabase::default();
    let file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("instances.luc"),
        source.to_owned(),
    );
    project_diagnostics(
        &db,
        Project::new(&db, vec![file], Vec::new(), Vec::new(), None),
    )
}

#[test]
fn module_ports_are_checked_against_resolved_child_interfaces() {
    let output = check(
        "module child #(WIDTH = 8d8) (input data[WIDTH], input ready, output result[WIDTH]) {}\nmodule parent (input data[8], output result[8]) {\n    child u (.data(data), .ready(data), .result(result))\n}\n",
    );
    assert_eq!(
        output
            .iter()
            .filter(|diagnostic| diagnostic.code == "L0205")
            .count(),
        1
    );
    assert!(!output.iter().any(|diagnostic| diagnostic.code == "L0401"));
    assert!(!output.iter().any(|diagnostic| diagnostic.code == "L0405"));
    assert!(!output.iter().any(|diagnostic| diagnostic.code == "L0406"));
}

#[test]
fn missing_unknown_and_duplicate_instance_connections_are_reported() {
    let output = check(
        "module child #(WIDTH = 8d8) (input data[WIDTH], input ready) {}\nmodule parent (input data[8]) {\n    child u (#WIDTH(8d4), .data(data), .data(data), .unknown(data))\n    child v (#NOPE(1), .data(data))\n    Ghost ghost ()\n}\n",
    );
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0401"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0403"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0404"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0405"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0406"));
}

#[test]
fn dff_requires_clock_and_rejects_mutually_exclusive_resets() {
    let output = check(
        "module dffs (input clk, input rst, input arst, output q1, output q2) {\n    sig d[8] = 0\n    dff missingClock[8] (.d(d), .q(q1))\n    dff badReset[8] (.clk(clk), .rst(rst), .arst(arst), .d(d), .q(q2))\n}\n",
    );
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0411"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0412"));
}

#[test]
fn instance_array_ports_match_outer_array_dimensions_and_inout_rules() {
    let output = check(
        "module child (inout bus[8]) {}\nmodule top (input scalar) {\n    child blocks[4] (.bus(scalar))\n}\n",
    );
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0201"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0408"));
}

#[test]
fn parameter_constraints_are_checked_with_concrete_instance_values() {
    let output = check(
        "module child #(WIDTH = 8d8: WIDTH == 8d8) () {}\nmodule top () {\n    child c (#WIDTH(8d4))\n}\n",
    );
    assert!(
        output.iter().any(|diagnostic| diagnostic.code == "L0410"),
        "{output:#?}"
    );
}

#[test]
fn external_interfaces_participate_in_connection_checks() {
    let db = AnalysisDatabase::default();
    let file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("top.luc"),
        "module top () {\n    vendor_core core (.input_data(data))\n}\n".to_owned(),
    );
    let external = ExternalModule::new(
        &db,
        ModuleInterface {
            name: "vendor_core".to_owned(),
            params: Vec::new(),
            ports: vec![PortInfo {
                name: "input_data".to_owned(),
                direction: Direction::Input,
                signed: false,
                width: lucid_analysis::value::Width::Bits(8),
                sv_dims: None,
            }],
        },
        None,
    );
    let project = Project::new(&db, vec![file], Vec::new(), vec![external], None);
    let diagnostics = project_diagnostics(&db, project);
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0110")
    );
    assert!(
        !diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0401")
    );
}
