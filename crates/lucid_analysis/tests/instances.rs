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
fn unknown_module_instantiation_reports_l0401() {
    let output = check("module parent () {\n    Ghost ghost ()\n}\n");
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0401"));
}

#[test]
fn unknown_param_and_port_connections_report_l0403_and_l0405() {
    let output = check(
        "module child #(WIDTH = 8d8) (input data[WIDTH]) {}\nmodule parent (input data[8]) {\n    child u (#NOPE(1), .data(data), .unknown(data))\n}\n",
    );
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0403"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0405"));
}

#[test]
fn duplicate_port_connection_reports_l0404() {
    let output = check(
        "module child (input data[8]) {}\nmodule parent (input data[8]) {\n    child u (.data(data), .data(data))\n}\n",
    );
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0404"));
}

#[test]
fn missing_required_port_reports_l0406() {
    let output = check(
        "module child (input data[8], input ready) {}\nmodule parent (input data[8]) {\n    child u (.data(data))\n}\n",
    );
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0406"));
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
                sv_unpacked_dims: Vec::new(),
                sv_dims_default_only: false,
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

#[test]
fn dff_unknown_signal_and_parameter_report_l0413_and_l0414() {
    let output =
        check("module top (input clk) {\n    dff reg (.clk(clk), .bogus(clk), #BOGUS(1))\n}\n");
    assert!(output.iter().any(|d| d.code == "L0413"), "{output:#?}");
    assert!(output.iter().any(|d| d.code == "L0414"), "{output:#?}");
}

#[test]
fn dff_duplicate_connection_reports_l0302() {
    let output =
        check("module top (input clk) {\n    .clk(clk) {\n        dff reg (.clk(clk))\n    }\n}\n");
    assert!(output.iter().any(|d| d.code == "L0302"), "{output:#?}");
}

#[test]
fn dff_clk_and_rst_warn_on_multibit_and_error_on_non_simple() {
    use alchitry_diagnostics::Severity;

    let multibit =
        check("module top (input clk[2], input rst[2]) {\n    dff reg (.clk(clk), .rst(rst))\n}\n");
    let warnings: Vec<_> = multibit
        .iter()
        .filter(|d| d.code == "L0201" && d.severity == Severity::Warning)
        .collect();
    assert_eq!(warnings.len(), 2, "{multibit:#?}");

    let non_simple = check(
        "module top (input clk[2][2], input rst[2][2]) {\n    dff reg (.clk(clk), .rst(rst))\n}\n",
    );
    let errors: Vec<_> = non_simple
        .iter()
        .filter(|d| d.code == "L0201" && d.severity == Severity::Error)
        .collect();
    assert_eq!(errors.len(), 2, "{non_simple:#?}");
}

#[test]
fn dff_q_rejects_readonly_input_and_non_signal() {
    let readonly =
        check("module top (input clk, input ro) {\n    dff reg (.clk(clk), .q(ro))\n}\n");
    assert!(readonly.iter().any(|d| d.code == "L0303"), "{readonly:#?}");

    let non_signal = check("module top (input clk) {\n    dff reg (.clk(clk), .q(1b0))\n}\n");
    assert!(
        non_signal.iter().any(|d| d.code == "L0413"),
        "{non_signal:#?}"
    );
}

#[test]
fn dff_init_checks_constantness_and_dimensions() {
    let non_const = check(
        "module top (input clk, input din[8]) {\n    dff reg[8] (.clk(clk), #INIT(din))\n}\n",
    );
    assert!(
        non_const.iter().any(|d| d.code == "L0202"),
        "{non_const:#?}"
    );

    let bad_dims =
        check("module top (input clk) {\n    dff reg[8] (.clk(clk), #INIT({4d1, 4d2}))\n}\n");
    assert!(bad_dims.iter().any(|d| d.code == "L0201"), "{bad_dims:#?}");
}

#[test]
fn output_port_rejects_non_signal_and_readonly_targets() {
    let non_signal = check(
        "module child (output o) { always { o = 0; } }\nmodule top () {\n    child c (.o(1b0))\n}\n",
    );
    assert!(
        non_signal.iter().any(|d| d.code == "L0407"),
        "{non_signal:#?}"
    );

    let readonly = check(
        "module child (output o) { always { o = 0; } }\nmodule top (input ro) {\n    child c (.o(ro))\n}\n",
    );
    assert!(readonly.iter().any(|d| d.code == "L0303"), "{readonly:#?}");

    let const_target = check(
        "module child (output o) { always { o = 0; } }\nmodule top () {\n    const C = 1b0\n    child c (.o(C))\n}\n",
    );
    assert!(
        const_target.iter().any(|d| d.code == "L0303"),
        "{const_target:#?}"
    );
}

#[test]
fn instance_array_inout_via_connection_block_reports_l0409() {
    let output = check(
        "module child (inout pin) {}\nmodule top (inout pin) {\n    .pin(pin) {\n        child c[2]\n    }\n}\n",
    );
    assert!(output.iter().any(|d| d.code == "L0409"), "{output:#?}");
}

#[test]
fn instance_name_case_and_duplicates_report_l0301_and_l0302() {
    let output = check(
        "module child () {}\nmodule top () {\n    child BadName ()\n    child dup ()\n    child dup ()\n}\n",
    );
    assert!(output.iter().any(|d| d.code == "L0301"), "{output:#?}");
    assert!(output.iter().any(|d| d.code == "L0302"), "{output:#?}");
}

#[test]
fn shorthand_port_and_param_missing_local_signal_report_l0110() {
    let output = check(
        "module child #(SIZE = 8) (input data[SIZE]) {}\nmodule top () {\n    child c (#SIZE, .data)\n}\n",
    );
    assert_eq!(
        output.iter().filter(|d| d.code == "L0110").count(),
        2,
        "{output:#?}"
    );
}

#[test]
fn multidim_instance_array_checks_2d_params_and_per_instance_constraints() {
    let valid = check(
        "module child #(ID = 8d1 : ID > 0) (output o[8]) { always { o = ID; } }\nmodule top (output o[2][2][8]) {\n    child c[2][2] (#ID({{8d1, 8d2}, {8d3, 8d4}}), .o(o))\n}\n",
    );
    assert!(
        valid.iter().all(|d| d.code != "L0201" && d.code != "L0410"),
        "{valid:#?}"
    );

    let failing_constraint = check(
        "module child #(ID = 8d1 : ID > 0) (output o[8]) { always { o = ID; } }\nmodule top (output o[2][2][8]) {\n    child c[2][2] (#ID({{8d1, 8d0}, {8d3, 8d4}}), .o(o))\n}\n",
    );
    assert!(
        failing_constraint.iter().any(|d| d.code == "L0410"),
        "{failing_constraint:#?}"
    );
}

#[test]
fn fabric_clock_warning_fires_for_dff_and_combinational_clocks() {
    let dff_clk = check(
        "module top (input clk, output o) {\n    dff div[4] (.clk(clk))\n    dff slow (.clk(div.q[3]))\n    always {\n        div.d = div.q + 1\n        slow.d = ~slow.q\n        o = slow.q\n    }\n}\n",
    );
    assert!(
        dff_clk.iter().any(|d| d.code == "L0701"),
        "expected L0701 for DFF-driven clock: {dff_clk:#?}"
    );

    let comb_clk = check(
        "module top (input clk, input en, output o) {\n    dff gated (.clk(clk & en))\n    always {\n        gated.d = ~gated.q\n        o = gated.q\n    }\n}\n",
    );
    assert!(
        comb_clk.iter().any(|d| d.code == "L0701"),
        "expected L0701 for combinational clock: {comb_clk:#?}"
    );

    let clean_clk = check(
        "module top (input clk, output o) {\n    dff reg (.clk(clk))\n    always {\n        reg.d = ~reg.q\n        o = reg.q\n    }\n}\n",
    );
    assert!(
        !clean_clk.iter().any(|d| d.code == "L0701"),
        "unexpected L0701 on primary clock: {clean_clk:#?}"
    );
}

#[test]
fn fabric_clock_warning_allows_generic_parameters_and_constant_polarity_muxes() {
    // Parameter without a default value has `Constness::Fixed` when checked standalone.
    let generic_param = check(
        "module spi #(CPOL) (input sclk, output o) {\n    dff shift (.clk(sclk ^ CPOL))\n    always {\n        shift.d = ~shift.q\n        o = shift.q\n    }\n}\n",
    );
    assert!(
        !generic_param.iter().any(|d| d.code == "L0701"),
        "unexpected L0701 for generic parameter XOR polarity: {generic_param:#?}"
    );

    // Compound compile-time constant expression and constant-condition ternary polarity mux.
    let compound_and_ternary = check(
        "module spi #(CPOL = 1) (input sclk, output o) {\n    dff a (.clk(sclk ^ (CPOL == 1)))\n    dff b (.clk(CPOL == 1 ? ~sclk : sclk))\n    always {\n        a.d = ~a.q\n        b.d = a.q\n        o = b.q\n    }\n}\n",
    );
    assert!(
        !compound_and_ternary.iter().any(|d| d.code == "L0701"),
        "unexpected L0701 on constant polarity expressions: {compound_and_ternary:#?}"
    );

    // Dynamic ternary clock mux in fabric MUST still warn L0701.
    let dynamic_mux = check(
        "module top (input clk_a, input clk_b, input sel, output o) {\n    dff r (.clk(sel ? clk_a : clk_b))\n    always {\n        r.d = ~r.q\n        o = r.q\n    }\n}\n",
    );
    assert!(
        dynamic_mux.iter().any(|d| d.code == "L0701"),
        "expected L0701 on dynamic clock mux: {dynamic_mux:#?}"
    );
}
