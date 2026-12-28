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
fn multiple_drivers_across_always_blocks_reports_l0512() {
    let output = check(
        "module driver_checks (output result) {\n    sig multiple\n    always {\n        multiple = 1\n    }\n    always {\n        multiple = 0\n        result = multiple\n    }\n}\n",
    );
    let multi: Vec<_> = output.iter().filter(|d| d.code == "L0512").collect();
    assert_eq!(multi.len(), 1, "{output:#?}");
    assert_eq!(multi[0].labels.len(), 1);
    assert!(
        multi[0].labels[0]
            .message
            .contains("previously driven here")
    );
}

#[test]
fn conditional_write_reports_latch_and_read_before_write() {
    let output = check(
        "module driver_checks (input select, output result) {\n    sig temporary\n    always {\n        if (select) {\n            temporary = 1\n        }\n        result = temporary\n    }\n}\n",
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
fn unused_input_and_undriven_output_usage_diagnostics() {
    let output = check(
        "module usage (input unusedInput, output driven, output neverDriven) {\n    always {\n        driven = 1\n    }\n}\n",
    );
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0501"));
    assert!(output.iter().any(|diagnostic| diagnostic.code == "L0502"));
}

#[test]
fn internal_signal_and_const_usage_diagnostics() {
    let output = check(
        "module usage (output driven) {\n    const UNUSED_CONST = 1\n    sig readNoDriver\n    sig neverRead\n    always {\n        driven = readNoDriver\n    }\n}\n",
    );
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

#[test]
fn inout_port_usage_reports_l0503_l0504_and_l0505() {
    let module_inout = check("module top (inout pin) {}\n");
    assert!(
        module_inout.iter().any(|d| d.code == "L0504"),
        "{module_inout:#?}"
    );
    assert!(
        module_inout.iter().any(|d| d.code == "L0505"),
        "{module_inout:#?}"
    );

    let instance_inout = check("module child (inout pin) {}\nmodule top () {\n    child u ()\n}\n");
    assert!(
        instance_inout.iter().any(|d| d.code == "L0503"),
        "{instance_inout:#?}"
    );
    assert!(
        instance_inout.iter().any(|d| d.code == "L0504"),
        "{instance_inout:#?}"
    );
    assert!(
        instance_inout.iter().any(|d| d.code == "L0505"),
        "{instance_inout:#?}"
    );
}

#[test]
fn undriven_dff_d_reports_l0509() {
    let output = check(
        "module top (input clk, output o) {\n    dff reg (.clk(clk))\n    always {\n        o = reg.q\n    }\n}\n",
    );
    assert!(output.iter().any(|d| d.code == "L0509"), "{output:#?}");
}

#[test]
fn instance_output_and_always_write_conflict_reports_l0512_with_label() {
    let conflict = check(
        "module child (output o) { always { o = 1; } }\nmodule top (output out) {\n    sig val\n    child c (.o(val))\n    always {\n        val = 0\n        out = val\n    }\n}\n",
    );
    let multi: Vec<_> = conflict.iter().filter(|d| d.code == "L0512").collect();
    assert_eq!(multi.len(), 1, "{conflict:#?}");
    assert_eq!(multi[0].labels.len(), 1);
    assert!(
        multi[0].labels[0]
            .message
            .contains("previously driven here")
    );

    // Module-level `sig` initializer is a continuous driver and conflicts with another driver.
    let init_then_always = check(
        "module top (output out) {\n    sig val = 1\n    always {\n        val = 0\n        out = val\n    }\n}\n",
    );
    let init_multi: Vec<_> = init_then_always
        .iter()
        .filter(|d| d.code == "L0512")
        .collect();
    assert_eq!(init_multi.len(), 1, "{init_then_always:#?}");
    assert_eq!(init_multi[0].labels.len(), 1);
    assert!(
        init_multi[0].labels[0]
            .message
            .contains("previously driven here")
    );

    let init_then_instance = check(
        "module child (output o) { always { o = 1; } }\nmodule top (output out) {\n    sig val = 1\n    child c (.o(val))\n    always {\n        out = val\n    }\n}\n",
    );
    assert!(
        init_then_instance.iter().any(|d| d.code == "L0512"),
        "{init_then_instance:#?}"
    );

    let dff_d_then_always = check(
        "module top (input clk, input a, output out) {\n    dff reg (.clk(clk), .d(a))\n    always {\n        reg.d = ~a\n        out = reg.q\n    }\n}\n",
    );
    assert!(
        dff_d_then_always.iter().any(|d| d.code == "L0512"),
        "{dff_d_then_always:#?}"
    );
}

#[test]
fn extern_files_are_skipped_by_driver_analysis() {
    let db = AnalysisDatabase::default();
    let extern_file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("ext.luc"),
        "module ext (input unused_in, output undriven_out) {}\n".to_owned(),
    );
    let output = project_diagnostics(
        &db,
        Project::new(&db, Vec::new(), vec![extern_file], Vec::new(), None),
    );
    assert!(
        output.iter().all(|d| !d.code.starts_with("L05")),
        "{output:#?}"
    );
}

#[test]
fn case_with_and_without_default_tracks_latch_coverage() {
    let without_default = check(
        "module top (input sel[2], output o) {\n    always {\n        case (sel) {\n            0: o = 0\n            1: o = 1\n        }\n    }\n}\n",
    );
    assert!(
        without_default.iter().any(|d| d.code == "L0513"),
        "{without_default:#?}"
    );

    let with_default = check(
        "module top (input sel[2], output o) {\n    always {\n        case (sel) {\n            0: o = 0\n            default: o = 1\n        }\n    }\n}\n",
    );
    assert!(
        !with_default.iter().any(|d| d.code == "L0513"),
        "{with_default:#?}"
    );
}

#[test]
fn if_else_if_else_chain_tracks_full_and_missing_coverage() {
    let full = check(
        "module top (input a, input b, output o) {\n    always {\n        if (a) {\n            o = 1\n        } else if (b) {\n            o = 0\n        } else {\n            o = 1\n        }\n    }\n}\n",
    );
    assert!(!full.iter().any(|d| d.code == "L0513"), "{full:#?}");

    let missing_else = check(
        "module top (input a, input b, output o) {\n    always {\n        if (a) {\n            o = 1\n        } else if (b) {\n            o = 0\n        }\n    }\n}\n",
    );
    assert!(
        missing_else.iter().any(|d| d.code == "L0513"),
        "{missing_else:#?}"
    );
}

#[test]
fn fixed_width_selectors_track_partial_full_and_dynamic_driver_coverage() {
    let full = check(
        "module top (output o[8]) {\n    always {\n        o[0+:4] = 4d1\n        o[7-:4] = 4d2\n    }\n}\n",
    );
    assert!(
        full.iter().all(|d| d.code != "L0513" && d.code != "L0515"),
        "{full:#?}"
    );

    let partial =
        check("module top (output o[8]) {\n    always {\n        o[0+:4] = 4d1\n    }\n}\n");
    assert!(partial.iter().any(|d| d.code == "L0515"), "{partial:#?}");

    let dynamic = check(
        "module top (input idx[2], output o[8]) {\n    always {\n        o[idx+:4] = 4d1\n    }\n}\n",
    );
    assert!(dynamic.iter().any(|d| d.code == "L0513"), "{dynamic:#?}");
}

#[test]
fn always_local_sig_checks_read_before_write_without_latch_or_partial_driver_errors() {
    let uninit_read = check(
        "module top (output o[8]) {\n    always {\n        sig tmp[8]\n        o = tmp\n    }\n}\n",
    );
    assert!(
        uninit_read.iter().any(|d| d.code == "L0514"),
        "{uninit_read:#?}"
    );
    assert!(
        uninit_read
            .iter()
            .all(|d| d.code != "L0513" && d.code != "L0515"),
        "{uninit_read:#?}"
    );

    let conditional_unread_or_reassigned = check(
        "module top (input sel, input a[8], output o1[8], output o2[8]) {\n    always {\n        sig branch_only[8]\n        sig reassigned[8]\n        if (sel) {\n            branch_only = a\n            o1 = branch_only\n            reassigned = a\n        } else {\n            o1 = 8d0\n        }\n        reassigned = 8hFF\n        o2 = reassigned\n    }\n}\n",
    );
    assert!(
        conditional_unread_or_reassigned.is_empty(),
        "{conditional_unread_or_reassigned:#?}"
    );

    let conditional_read_after = check(
        "module top (input sel, input a[8], output o[8]) {\n    always {\n        sig tmp[8]\n        if (sel) {\n            tmp = a\n        }\n        o = tmp\n    }\n}\n",
    );
    assert!(
        conditional_read_after.iter().any(|d| d.code == "L0514"),
        "{conditional_read_after:#?}"
    );
    assert!(
        conditional_read_after.iter().all(|d| d.code != "L0513"),
        "{conditional_read_after:#?}"
    );

    let partial_slice_written_bits_read = check(
        "module top (input a[4], output o[4]) {\n    always {\n        sig tmp[8]\n        tmp[3:0] = a\n        o = tmp[3:0]\n    }\n}\n",
    );
    assert!(
        partial_slice_written_bits_read.is_empty(),
        "{partial_slice_written_bits_read:#?}"
    );

    let partial_slice_unwritten_bits_read = check(
        "module top (input a[4], output o[4]) {\n    always {\n        sig tmp[8]\n        tmp[3:0] = a\n        o = tmp[7:4]\n    }\n}\n",
    );
    assert!(
        partial_slice_unwritten_bits_read
            .iter()
            .any(|d| d.code == "L0514"),
        "{partial_slice_unwritten_bits_read:#?}"
    );
    assert!(
        partial_slice_unwritten_bits_read
            .iter()
            .all(|d| d.code != "L0515"),
        "{partial_slice_unwritten_bits_read:#?}"
    );

    let nested_and_same_named_locals = check(
        "module top (input sel, input a, output o1, output o2, output o3) {\n    always {\n        if (sel) {\n            sig tmp = a\n            o1 = tmp\n        } else {\n            sig tmp\n            o1 = tmp\n        }\n        o2 = a\n    }\n    always {\n        sig tmp = ~a\n        o3 = tmp\n    }\n}\n",
    );
    assert!(
        nested_and_same_named_locals
            .iter()
            .any(|d| d.code == "L0514"),
        "{nested_and_same_named_locals:#?}"
    );
    assert!(
        nested_and_same_named_locals
            .iter()
            .all(|d| d.code != "L0512" && d.code != "L0513"),
        "{nested_and_same_named_locals:#?}"
    );
}

#[test]
fn allow_unconnected_suppresses_instance_output_warnings() {
    let base = "module child (input clk, output a, output b) {\n    always {\n        a = clk\n        b = ~clk\n    }\n}\n";

    let unsuppressed = check(&format!(
        "{base}module top (input clk) {{\n    child c (.clk(clk))\n}}\n"
    ));
    let l0511: Vec<_> = unsuppressed.iter().filter(|d| d.code == "L0511").collect();
    assert_eq!(l0511.len(), 2, "{unsuppressed:#?}");

    let allow_all = check(&format!(
        "{base}module top (input clk) {{\n    #[allow(unconnected)]\n    child c (.clk(clk))\n}}\n"
    ));
    assert!(allow_all.is_empty(), "{allow_all:#?}");

    let allow_one = check(&format!(
        "{base}module top (input clk) {{\n    #[allow(unconnected(a))]\n    child c (.clk(clk))\n}}\n"
    ));
    let remaining: Vec<_> = allow_one.iter().filter(|d| d.code == "L0511").collect();
    assert_eq!(remaining.len(), 1, "{allow_one:#?}");
    assert!(remaining[0].message.contains("c.b"), "{remaining:#?}");

    let allow_both_in_assign_block = check(&format!(
        "{base}module top (input clk) {{\n    .clk(clk) {{\n        #[allow(unconnected(a, b))]\n        child c\n    }}\n}}\n"
    ));
    assert!(
        allow_both_in_assign_block.is_empty(),
        "{allow_both_in_assign_block:#?}"
    );

    let invalid_ports = check(&format!(
        "{base}module top (input clk) {{\n    #[allow(unconnected(clk, missing))]\n    child c (.clk(clk))\n}}\n"
    ));
    let attr_diags: Vec<_> = invalid_ports.iter().filter(|d| d.code == "L0305").collect();
    assert_eq!(attr_diags.len(), 2, "{invalid_ports:#?}");
    assert!(
        attr_diags
            .iter()
            .any(|d| d.message.contains("is not an output port")),
        "{attr_diags:#?}"
    );
    assert!(
        attr_diags
            .iter()
            .any(|d| d.message.contains("Unknown port 'missing'")),
        "{attr_diags:#?}"
    );

    let invalid_attr = check(&format!(
        "{base}module top (input clk) {{\n    #[bogus]\n    #[allow(unknown_lint)]\n    child c (.clk(clk))\n}}\n"
    ));
    let invalid_attr_diags: Vec<_> = invalid_attr.iter().filter(|d| d.code == "L0305").collect();
    assert_eq!(invalid_attr_diags.len(), 2, "{invalid_attr:#?}");

    let async_reg_and_allow = check(&format!(
        "{base}module top (input clk) {{\n    #[async_reg]\n    #[allow(unconnected)]\n    child c (.clk(clk))\n}}\n"
    ));
    assert!(async_reg_and_allow.is_empty(), "{async_reg_and_allow:#?}");
}
