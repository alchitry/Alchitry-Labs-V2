use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use lucid_analysis::{AnalysisDatabase, Project, SourceFile, project_diagnostics};

fn check(source: &str) -> Vec<alchitry_diagnostics::Diagnostic> {
    let db = AnalysisDatabase::default();
    let file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("drivers.luc"),
        source.to_owned(),
    );
    project_diagnostics(
        &db,
        Project::new(&db, vec![file], Vec::new(), Vec::new(), None),
    )
}

#[test]
fn driver_analysis_reports_latches_read_before_write_and_multiple_drivers() {
    let output = check(
        "module driver_checks (input select, output result) {\n    sig temporary\n    sig multiple\n    always {\n        if (select) {\n            temporary = 1\n        }\n        result = temporary\n        multiple = 1\n    }\n    always {\n        multiple = 0\n    }\n}\n",
    );
    assert!(
        output.iter().any(|diagnostic| diagnostic.code == "L0512"),
        "{output:#?}"
    );
    assert!(
        output.iter().any(|diagnostic| diagnostic.code == "L0513"),
        "{output:#?}"
    );
    assert!(
        output.iter().any(|diagnostic| diagnostic.code == "L0514"),
        "{output:#?}"
    );
}

#[test]
fn usage_checks_report_unread_inputs_unused_constants_and_undriven_outputs() {
    let output = check(
        "module usage (input unusedInput, output driven, output neverDriven) {\n    const UNUSED_CONST = 1\n    sig readNoDriver\n    sig neverRead\n    always {\n        driven = readNoDriver\n    }\n}\n",
    );
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0501"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0502"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0506"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0507"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0508"));
}

#[test]
fn constants_used_only_in_signal_and_dff_widths_are_not_reported_unused() {
    let output = check(
        "module width_constants (input clk) {\n    const SIG_WIDTH = 8\n    const DFF_WIDTH = 4\n    const ARRAY_SIZE = 2\n    const ELEMENT_WIDTH = 3\n    sig data[SIG_WIDTH]\n    .clk(clk) {\n        dff address[DFF_WIDTH]\n        dff memory[ARRAY_SIZE][ELEMENT_WIDTH]\n    }\n}\n",
    );
    assert!(
        output.iter().all(|diagnostic| diagnostic.code != "L0508"),
        "{output:#?}"
    );
}

#[test]
fn constants_used_only_in_instance_parameters_and_arrays_are_not_reported_unused() {
    let output = check(
        "module counter #(\n    SIZE = 8,\n    DIV = 0,\n    TOP = 0\n) (\n    input clk,\n    input rst,\n    output value[SIZE]\n) {\n    always {\n        value = 0\n    }\n}\nmodule parent #(\n    DIGITS = 4,\n    DIV = 16\n) (\n    input clk,\n    input rst,\n    output out[2]\n) {\n    const DIGIT_BITS = $clog2(DIGITS)\n    const TOP_OFFSET = 1\n    const INHERITED_SIZE = 2\n    const SIZE = 2\n    const COUNT = 2\n    .clk(clk), .rst(rst) {\n        counter ctr (#DIV(DIV), #SIZE(DIGIT_BITS), #TOP(DIGITS - TOP_OFFSET))\n        counter shorthand (#SIZE)\n        counter arr[COUNT] (#SIZE(2))\n    }\n    #SIZE(INHERITED_SIZE) {\n        .clk(clk), .rst(rst) {\n            counter inherited_ctr\n        }\n    }\n    always {\n        out = ctr.value | shorthand.value | arr.value[0] | inherited_ctr.value\n    }\n}\n",
    );
    assert!(
        output.iter().all(|diagnostic| diagnostic.code != "L0508"),
        "{output:#?}"
    );
}

#[test]
fn constants_and_signals_used_in_dff_parameters_and_expressions_are_not_reported_unused() {
    let output = check(
        "module dff_connections (input clk, input rst_n, input data[8], output out[8]) {\n    const INIT_VAL = 8d1\n    const INIT_OFFSET = 8d2\n    const INIT = 8d3\n    const DATA_OFFSET = 8d1\n    .clk {\n        dff direct[8] (.rst(~rst_n), .d(data + DATA_OFFSET), #INIT(INIT_VAL + INIT_OFFSET))\n        dff shorthand[8] (.d(direct.q), #INIT)\n    }\n    always {\n        out = shorthand.q\n    }\n}\n",
    );
    assert!(
        output.iter().all(|diagnostic| diagnostic.code != "L0501"),
        "{output:#?}"
    );
    assert!(
        output.iter().all(|diagnostic| diagnostic.code != "L0508"),
        "{output:#?}"
    );
}

#[test]
fn empty_parameter_connection_does_not_mark_same_named_constant_used() {
    let output = check(
        "module child #(SIZE = 8) () {}\nmodule parent () {\n    const SIZE = 4\n    child c (#SIZE())\n}\n",
    );
    assert!(
        output.iter().any(|diagnostic| diagnostic.code == "L0417"),
        "{output:#?}"
    );
    assert!(
        output.iter().any(|diagnostic| diagnostic.code == "L0508"),
        "{output:#?}"
    );
}

#[test]
fn dff_and_instance_ports_are_included_in_usage_analysis() {
    let output = check(
        "module child (input data, output result) {}\nmodule top () {\n    sig d\n    sig q\n    dff reg[1] (.d(d), .q(q))\n    child u (.data(d))\n}\n",
    );
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0411"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0510"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0511"));
}
