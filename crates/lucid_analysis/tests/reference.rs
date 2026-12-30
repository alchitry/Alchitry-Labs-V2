use std::path::PathBuf;

use alchitry_diagnostics::{FileId, Severity};
use lucid_analysis::{
    AnalysisDatabase, Project, Scope, SourceFile,
    eval::{EvalDiagnostic, Evaluator},
    project_diagnostics,
    value::{Bit, BitList, ExprInfo, StructMember, StructType, Value, Width},
};
use lucid_syntax::{ast, parse};
use num_bigint::BigInt;

fn expression(source: &str) -> ast::Expr {
    let parsed = parse(&format!(
        "module m () {{\n    const RESULT = {source}\n}}\n"
    ));
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    let module = parsed
        .tree()
        .items()
        .find_map(|item| match item {
            ast::Item::Module(module) => Some(module),
            _ => None,
        })
        .unwrap();
    module
        .body()
        .unwrap()
        .stats()
        .find_map(|stat| match stat {
            ast::Stat::Const(constant) => constant.value(),
            _ => None,
        })
        .unwrap()
}

fn evaluate(source: &str) -> (ExprInfo, Vec<EvalDiagnostic>) {
    evaluate_in_scope(source, &Scope::default())
}

fn evaluate_in_scope(source: &str, scope: &Scope) -> (ExprInfo, Vec<EvalDiagnostic>) {
    let expression = expression(source);
    let mut diagnostics = Vec::new();
    let value = Evaluator::new(scope, &mut diagnostics).evaluate(&expression);
    (value, diagnostics)
}

fn bits(info: &ExprInfo) -> &BitList {
    match &info.value {
        Value::Bits(bits) => bits,
        value => panic!("expected bits, got {value:?}"),
    }
}

fn integer(info: &ExprInfo) -> BigInt {
    info.value
        .integer()
        .expect("expected a fully known integer")
}

fn analyze(source: &str) -> Vec<alchitry_diagnostics::Diagnostic> {
    let parsed = parse(source);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    let db = AnalysisDatabase::default();
    let file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("reference.luc"),
        source.to_owned(),
    );
    project_diagnostics(
        &db,
        Project::new(&db, vec![file], Vec::new(), Vec::new(), None),
    )
}

fn contains_code(diagnostics: &[alchitry_diagnostics::Diagnostic], code: &str) -> bool {
    diagnostics.iter().any(|diagnostic| diagnostic.code == code)
}

#[test]
fn evaluator_operator_precedence_and_values_match_reference_examples() {
    for (source, expected) in [
        ("5 + 2 * 6", 17),
        ("(5 + 2) * 6", 42),
        ("-2b11", -3),
        ("~4b0101", 10),
        ("!4b0101", 0),
        ("4b0110 << 1", 12),
        ("4b1100 >> 1", 6),
        ("4b1100 & 4b1010", 8),
        ("4b1100 | 4b1010", 14),
        ("4b1100 ^ 4b1010", 6),
        ("&4b1111", 1),
        ("|4b0000", 0),
        ("^4b0111", 1),
        ("$signed(4b1111) < $signed(4b0001)", 1),
        ("4b1111 < $signed(4b0001)", 0),
        ("4d3 == 4d3", 1),
        ("2 && 0", 0),
        ("2 || 0", 1),
        ("1 ? 4b1010 : 4b0101", 10),
    ] {
        let (value, diagnostics) = evaluate(source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:#?}");
        assert_eq!(integer(&value), BigInt::from(expected), "{source}");
    }

    let (shift, diagnostics) = evaluate("$signed(4b1100) >>> 1");
    assert!(diagnostics.is_empty());
    assert_eq!(integer(&shift), BigInt::from(-2));
    assert!(bits(&shift).signed);

    // Shifts follow SystemVerilog (IEEE 1800 §11.8.1): all four shift operators
    // preserve the signedness of the left-hand operand.
    let (log_shr, diagnostics) = evaluate("$signed(4b1100) >> 1");
    assert!(diagnostics.is_empty());
    assert_eq!(integer(&log_shr), BigInt::from(6));
    assert!(bits(&log_shr).signed);

    let (log_shr_zero, diagnostics) = evaluate("$signed(4b1100) >> 0");
    assert!(diagnostics.is_empty());
    assert_eq!(integer(&log_shr_zero), BigInt::from(-4));
    assert!(bits(&log_shr_zero).signed);

    let (log_shl, diagnostics) = evaluate("$signed(4b1100) << 1");
    assert!(diagnostics.is_empty());
    assert_eq!(integer(&log_shl), BigInt::from(-8));
    assert!(bits(&log_shl).signed);

    let (arith_shl, diagnostics) = evaluate("$signed(4b1100) <<< 1");
    assert!(diagnostics.is_empty());
    assert_eq!(integer(&arith_shl), BigInt::from(-8));
    assert!(bits(&arith_shl).signed);

    let (unsigned_ashr, diagnostics) = evaluate("4b1100 >>> 1");
    assert!(diagnostics.is_empty());
    assert_eq!(integer(&unsigned_ashr), BigInt::from(6));
    assert!(!bits(&unsigned_ashr).signed);
}

#[test]
fn evaluator_literal_widths_unknown_padding_and_truncation_match_reference() {
    let (unknown, diagnostics) = evaluate("b01xz");
    assert!(diagnostics.is_empty());
    assert_eq!(
        bits(&unknown).bits,
        vec![Bit::Bz, Bit::Bx, Bit::B1, Bit::B0]
    );

    let (padded, diagnostics) = evaluate("12hx0");
    assert!(diagnostics.is_empty());
    assert_eq!(bits(&padded).bits.len(), 12);
    assert!(bits(&padded).bits[..4].iter().all(|bit| *bit == Bit::B0));
    assert!(bits(&padded).bits[4..].iter().all(|bit| *bit == Bit::Bx));

    let (z_padded, diagnostics) = evaluate("12hz0");
    assert!(diagnostics.is_empty());
    assert_eq!(bits(&z_padded).bits.len(), 12);
    assert!(bits(&z_padded).bits[..4].iter().all(|bit| *bit == Bit::B0));
    assert!(bits(&z_padded).bits[4..].iter().all(|bit| *bit == Bit::Bz));

    let (zero_padded, diagnostics) = evaluate("12h0x");
    assert!(diagnostics.is_empty());
    assert_eq!(bits(&zero_padded).bits.len(), 12);
    assert!(
        bits(&zero_padded).bits[..4]
            .iter()
            .all(|bit| *bit == Bit::Bx)
    );
    assert!(
        bits(&zero_padded).bits[4..]
            .iter()
            .all(|bit| *bit == Bit::B0)
    );

    let (signed_x_padded, diagnostics) = evaluate("8shx");
    assert!(diagnostics.is_empty());
    assert_eq!(bits(&signed_x_padded).bits.len(), 8);
    assert!(bits(&signed_x_padded).signed);
    assert!(
        bits(&signed_x_padded)
            .bits
            .iter()
            .all(|bit| *bit == Bit::Bx)
    );

    let (truncated, diagnostics) = evaluate("4d300");
    assert_eq!(integer(&truncated), BigInt::from(12));
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].code, "L0205");
}

#[test]
fn signed_literals_negation_xz_extension_and_precedence_evaluate_per_sv() {
    let (sd8, diagnostics) = evaluate("sd8");
    assert!(diagnostics.is_empty());
    assert_eq!(sd8.width(), Width::Bits(5));
    assert!(bits(&sd8).signed);
    assert_eq!(integer(&sd8), BigInt::from(8));

    let (sd1, diagnostics) = evaluate("sd1");
    assert!(diagnostics.is_empty());
    assert_eq!(sd1.width(), Width::Bits(2));
    assert!(bits(&sd1).signed);
    assert_eq!(integer(&sd1), BigInt::from(1));

    let (sd0, diagnostics) = evaluate("sd0");
    assert!(diagnostics.is_empty());
    assert_eq!(sd0.width(), Width::Bits(1));
    assert!(bits(&sd0).signed);
    assert_eq!(integer(&sd0), BigInt::from(0));

    let (sb_pos, diagnostics) = evaluate("4sb0010");
    assert!(diagnostics.is_empty());
    assert_eq!(sb_pos.width(), Width::Bits(4));
    assert!(bits(&sb_pos).signed);
    assert_eq!(integer(&sb_pos), BigInt::from(2));

    let (sh_ff, diagnostics) = evaluate("8shFF");
    assert!(diagnostics.is_empty());
    assert_eq!(sh_ff.width(), Width::Bits(8));
    assert!(bits(&sh_ff).signed);
    assert_eq!(integer(&sh_ff), BigInt::from(-1));

    let (sb_neg, diagnostics) = evaluate("sb1011");
    assert!(diagnostics.is_empty());
    assert_eq!(sb_neg.width(), Width::Bits(4));
    assert!(bits(&sb_neg).signed);
    assert_eq!(integer(&sb_neg), BigInt::from(-5));

    let (sh_f, diagnostics) = evaluate("shF");
    assert!(diagnostics.is_empty());
    assert_eq!(sh_f.width(), Width::Bits(4));
    assert!(bits(&sh_f).signed);
    assert_eq!(integer(&sh_f), BigInt::from(-1));

    let (wide_sh_f, diagnostics) = evaluate("8shF");
    assert!(diagnostics.is_empty());
    assert_eq!(wide_sh_f.width(), Width::Bits(8));
    assert!(bits(&wide_sh_f).signed);
    assert_eq!(integer(&wide_sh_f), BigInt::from(15));

    let (neg_min, diagnostics) = evaluate("-4sb1000");
    assert!(diagnostics.is_empty());
    assert_eq!(neg_min.width(), Width::Bits(5));
    assert!(bits(&neg_min).signed);
    assert_eq!(integer(&neg_min), BigInt::from(8));

    let (neg_sb1, diagnostics) = evaluate("-sb1");
    assert!(diagnostics.is_empty());
    assert_eq!(neg_sb1.width(), Width::Bits(2));
    assert!(bits(&neg_sb1).signed);
    assert_eq!(integer(&neg_sb1), BigInt::from(1));

    let (sbx, diagnostics) = evaluate("sbx");
    assert!(diagnostics.is_empty());
    assert_eq!(bits(&sbx).bits, vec![Bit::Bx]);
    assert!(bits(&sbx).signed);

    let (sbz, diagnostics) = evaluate("sbz");
    assert!(diagnostics.is_empty());
    assert_eq!(bits(&sbz).bits, vec![Bit::Bz]);
    assert!(bits(&sbz).signed);

    let (resized_bx0, diagnostics) = evaluate("$resize(bx0, 8)");
    assert!(diagnostics.is_empty());
    assert_eq!(
        bits(&resized_bx0).bits,
        vec![
            Bit::B0,
            Bit::Bx,
            Bit::Bx,
            Bit::Bx,
            Bit::Bx,
            Bit::Bx,
            Bit::Bx,
            Bit::Bx
        ]
    );

    let (tern_z, diagnostics) = evaluate("0 ? 8hA5 : bz");
    assert!(diagnostics.is_empty());
    assert_eq!(bits(&tern_z).bits, vec![Bit::Bz; 8]);

    // SystemVerilog precedence: `&` binds looser than `==`, and unary reductions bind at prefix level.
    let (and_eq, diagnostics) = evaluate("4b0001 & 4b0010 == 4b0010");
    assert!(diagnostics.is_empty());
    assert_eq!(integer(&and_eq), BigInt::from(1));

    let (red_or_and, diagnostics) = evaluate("|4b0010 & 1b1");
    assert!(diagnostics.is_empty());
    assert_eq!(integer(&red_or_and), BigInt::from(1));

    let (red_and_or, diagnostics) = evaluate("&4b1010 | 1b1");
    assert!(diagnostics.is_empty());
    assert_eq!(integer(&red_and_or), BigInt::from(1));
}

#[test]
fn cdiv_signed_unsigned_and_mixed_rounding_and_widths() {
    let (positive_cdiv, diagnostics) = evaluate("$cdiv(7, 2)");
    assert!(diagnostics.is_empty());
    assert_eq!(positive_cdiv.width(), Width::Bits(3));
    assert!(!bits(&positive_cdiv).signed);
    assert_eq!(integer(&positive_cdiv), BigInt::from(4));

    let (signed_positive_cdiv, diagnostics) = evaluate("$cdiv($signed(8d7), $signed(8d2))");
    assert!(diagnostics.is_empty());
    assert_eq!(signed_positive_cdiv.width(), Width::Bits(4));
    assert!(bits(&signed_positive_cdiv).signed);
    assert_eq!(integer(&signed_positive_cdiv), BigInt::from(4));

    let (negative_cdiv, diagnostics) = evaluate("$cdiv($signed(-8d7), $signed(8d2))");
    assert!(diagnostics.is_empty());
    assert_eq!(negative_cdiv.width(), Width::Bits(3));
    assert!(bits(&negative_cdiv).signed);
    assert_eq!(integer(&negative_cdiv), BigInt::from(-3));

    let (negative_denominator_cdiv, diagnostics) = evaluate("$cdiv($signed(-8d7), $signed(-8d2))");
    assert!(diagnostics.is_empty());
    assert_eq!(negative_denominator_cdiv.width(), Width::Bits(4));
    assert!(bits(&negative_denominator_cdiv).signed);
    assert_eq!(integer(&negative_denominator_cdiv), BigInt::from(4));

    let (mixed_cdiv, diagnostics) = evaluate("$cdiv($signed(-8d7), 8d2)");
    assert!(diagnostics.is_empty());
    assert_eq!(mixed_cdiv.width(), Width::Bits(7));
    assert!(!bits(&mixed_cdiv).signed);
    assert_eq!(integer(&mixed_cdiv), BigInt::from(125));
}

#[test]
fn resize_preserves_signed_extension() {
    let (resized, diagnostics) = evaluate("$resize($signed(4b1000), 8)");
    assert!(diagnostics.is_empty());
    assert_eq!(resized.width(), Width::Bits(8));
    assert_eq!(integer(&resized), BigInt::from(-8));
    assert!(bits(&resized).signed);
}

#[test]
fn width_dimension_argument_warns_with_a_refactoring_suggestion() {
    let (value, diagnostics) = evaluate("$width({8b0, 8b1}, 1)");
    assert_eq!(integer(&value), BigInt::from(8));
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].severity, Severity::Warning);
    assert_eq!(diagnostics[0].code, "L0206");
    assert!(
        diagnostics[0].message.contains("$width({8b0, 8b1}[0])"),
        "{}",
        diagnostics[0].message
    );
}

#[test]
fn width_single_argument_returns_outer_array_size() {
    let (value, diagnostics) = evaluate("$width({4b0, 4b0})");
    assert!(diagnostics.is_empty());
    assert_eq!(integer(&value), BigInt::from(2));

    let (value, diagnostics) = evaluate("$width(4b0)");
    assert!(diagnostics.is_empty());
    assert_eq!(integer(&value), BigInt::from(4));

    let mut scope = Scope::default();
    scope.add_struct(StructType {
        id: 1,
        name: "color".to_owned(),
        members: vec![StructMember {
            name: "field".to_owned(),
            width: Width::Bits(8),
            signed: false,
            scalar: None,
        }],
    });
    let (value, diagnostics) = evaluate_in_scope("$width(<color>(.field(8d1)))", &scope);
    assert!(value.is_poisoned());
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0204")
    );
}

#[test]
fn evaluator_reports_test_only_functions_as_unsupported() {
    for source in ["$tick()", "$silent_tick()", "$assert(1)", "$print(1)"] {
        let (_, diagnostics) = evaluate(source);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "L0003"),
            "{source}: {diagnostics:#?}"
        );
    }
}

#[test]
fn parameter_constraint_violation_reports_l0410() {
    let constrained = analyze(
        "module child #(W = 8 : W > 4) (output o) {\n    always {\n        o = 0\n    }\n}\nmodule top (output o) {\n    child c (#W(2), .o(o))\n}\n",
    );
    assert!(contains_code(&constrained, "L0410"), "{constrained:#?}");
}

#[test]
fn parameter_constraint_cannot_reference_later_parameter() {
    let later_parameter = analyze("module child #(A = 1 : A < B, B = 2) (output o) {}\n");
    assert!(
        contains_code(&later_parameter, "L0110"),
        "{later_parameter:#?}"
    );
}

#[test]
fn array_parameter_allows_different_outer_dimension_and_rejects_inner_mismatch() {
    let compatible = analyze(
        "module child #(PARAM = {{8d1, 8d2}, {8d3, 8d4}, {8d5, 8d6}}) (output o) {\n    always {\n        o = PARAM[0][0][0]\n    }\n}\nmodule top (output o) {\n    child c (#PARAM({{8d1, 8d2}, {8d3, 8d4}}), .o(o))\n}\n",
    );
    assert!(!contains_code(&compatible, "L0201"), "{compatible:#?}");

    let incompatible = analyze(
        "module child #(PARAM = {{8d1, 8d2}, {8d3, 8d4}, {8d5, 8d6}}) (output o) {\n    always {\n        o = PARAM[0][0][0]\n    }\n}\nmodule top (output o) {\n    child c (#PARAM({{8d1, 8d2, 8d3}, {8d4, 8d5, 8d6}}), .o(o))\n}\n",
    );
    assert!(contains_code(&incompatible, "L0201"), "{incompatible:#?}");

    let bit_width_mismatch = analyze(
        "module child #(PARAM = {8d1, 8d2, 8d3}) (output o) {\n    always { o = 0; }\n}\nmodule top (output o) {\n    child c (#PARAM({4d1, 4d2}), .o(o))\n}\n",
    );
    assert!(
        contains_code(&bit_width_mismatch, "L0201"),
        "{bit_width_mismatch:#?}"
    );
}

#[test]
fn instance_array_parameter_must_match_instance_dimensions() {
    let instance_array_compatible = analyze(
        "module child #(PARAM = 8d0) (output o[8]) {\n    always {\n        o = PARAM\n    }\n}\nmodule top (output o[4][8]) {\n    child c[4] (#PARAM({8d1, 8d2, 8d3, 8d4}), .o(o))\n}\n",
    );
    assert!(
        !contains_code(&instance_array_compatible, "L0201"),
        "{instance_array_compatible:#?}"
    );

    let instance_array_incompatible = analyze(
        "module child #(PARAM = 8d0) (output o[8]) {\n    always {\n        o = PARAM\n    }\n}\nmodule top (output o[4][8]) {\n    child c[4] (#PARAM({8d1, 8d2, 8d3}), .o(o))\n}\n",
    );
    assert!(
        contains_code(&instance_array_incompatible, "L0201"),
        "{instance_array_incompatible:#?}"
    );

    let missing_instance_dimensions =
        analyze("module child #(P = 8d0) () {}\nmodule top () {\n    child c[2] (#P(8d1))\n}\n");
    assert!(
        contains_code(&missing_instance_dimensions, "L0201"),
        "{missing_instance_dimensions:#?}"
    );
}

#[test]
fn missing_required_parameter_reports_l0402() {
    let missing_required = analyze(
        "module child #(W ~ 8) (output o) {}\nmodule top (output o) {\n    child c (.o(o))\n}\n",
    );
    assert!(
        contains_code(&missing_required, "L0402"),
        "{missing_required:#?}"
    );

    let missing_required_without_default =
        analyze("module child #(W) () {}\nmodule top () {\n    child c ()\n}\n");
    assert!(
        contains_code(&missing_required_without_default, "L0402"),
        "{missing_required_without_default:#?}"
    );
}

#[test]
fn required_parameter_without_default_rejects_non_simple_value() {
    let non_simple_required_parameter =
        analyze("module child #(W) () {}\nmodule top () {\n    child c (#W({8d1, 8d2}))\n}\n");
    assert!(
        contains_code(&non_simple_required_parameter, "L0201"),
        "{non_simple_required_parameter:#?}"
    );
}

#[test]
fn instance_array_per_instance_params_producing_different_port_widths_report_l0201() {
    let per_instance_parameter_widths = analyze(
        "module child #(WIDTH = 8d1) (output o[WIDTH]) {\n    always { o = 0; }\n}\nmodule top () {\n    child c[2] (#WIDTH({8d1, 8d2}))\n}\n",
    );
    assert!(
        contains_code(&per_instance_parameter_widths, "L0201"),
        "{per_instance_parameter_widths:#?}"
    );
}

#[test]
fn connection_block_broadcasts_array_parameter_to_instance_array() {
    let shared_connection_block_parameter = analyze(
        "module child #(P = {8d1, 8d2, 8d3}) (output o[$width(P)]) {\n    always { o = 0; }\n}\nmodule top (output o[2][2]) {\n    #P({8d1, 8d2}) {\n        child c[2] (.o(o))\n    }\n}\n",
    );
    assert!(
        !contains_code(&shared_connection_block_parameter, "L0201"),
        "{shared_connection_block_parameter:#?}"
    );
}

#[test]
fn single_bit_ports_on_instance_arrays_use_the_innermost_instance_dimension_as_bits() {
    let valid_one_dimensional = analyze(
        "module child (input i, output o) {\n    always { o = i; }\n}\nmodule top (input i[8], output o[8]) {\n    child c[8] (.i(i), .o(o))\n}\n",
    );
    assert!(
        !contains_code(&valid_one_dimensional, "L0201"),
        "{valid_one_dimensional:#?}"
    );

    let valid_two_dimensional = analyze(
        "module child (input i, output o) {\n    always { o = i; }\n}\nmodule top (input i[4][8], output o[4][8]) {\n    child c[4][8] (.i(i), .o(o))\n}\n",
    );
    assert!(
        !contains_code(&valid_two_dimensional, "L0201"),
        "{valid_two_dimensional:#?}"
    );

    let invalid_size = analyze(
        "module child (input i, output o) {\n    always { o = i; }\n}\nmodule top (input i[4], output o[8]) {\n    child c[8] (.i(i), .o(o))\n}\n",
    );
    assert!(contains_code(&invalid_size, "L0201"), "{invalid_size:#?}");
}

#[test]
fn nested_connection_blocks_supply_clock_reset_and_parameters() {
    let valid_connections = analyze(
        "module child #(P = 8d0) (input i, output o[8]) {\n    always { o = P + i; }\n}\nmodule top (input clk, input rst, input i, output o[8][8]) {\n    #P(10) {\n        child a[8] (.i(i))\n    }\n    .clk(clk) {\n        .rst(rst) { dff state[8]; }\n    }\n    always { o = a.o; }\n}\n",
    );
    assert!(
        !contains_code(&valid_connections, "L0411"),
        "{valid_connections:#?}"
    );
}

#[test]
fn conditional_dff_d_assignment_uses_implicit_hold() {
    let implicit_hold = analyze(
        "module top (input clk, input button_pressed, output o[8]) {\n    dff state[8] (.clk(clk))\n    always {\n        if (button_pressed) { state.d = state.q + 1; }\n        o = state.q;\n    }\n}\n",
    );
    assert!(
        !contains_code(&implicit_hold, "L0509"),
        "{implicit_hold:#?}"
    );
}

#[test]
fn if_without_else_reports_latch_and_read_before_write() {
    let latch = analyze(
        "module top (input enable, output o) {\n    sig value\n    always {\n        if (enable) {\n            value = 1\n        }\n        o = value\n    }\n}\n",
    );
    assert!(contains_code(&latch, "L0513"), "{latch:#?}");
    assert!(contains_code(&latch, "L0514"), "{latch:#?}");
}

#[test]
fn multiple_always_drivers_report_l0512() {
    let multiple_drivers = analyze(
        "module top (output o) {\n    sig value\n    always {\n        value = 0\n    }\n    always {\n        value = 1\n        o = value\n    }\n}\n",
    );
    assert!(
        contains_code(&multiple_drivers, "L0512"),
        "{multiple_drivers:#?}"
    );
}

#[test]
fn writing_to_input_port_reports_l0303() {
    let read_only = analyze(
        "module top (input i, output o) {\n    always {\n        i = 1\n        o = i\n    }\n}\n",
    );
    assert!(contains_code(&read_only, "L0303"), "{read_only:#?}");
}

#[test]
fn inout_port_requires_inout_signal() {
    let inout_mismatch = analyze(
        "module child (inout pin) {}\nmodule top (input x) {\n    sig internal\n    child c (.pin(internal))\n    always { internal = x; }\n}\n",
    );
    assert!(
        contains_code(&inout_mismatch, "L0408"),
        "{inout_mismatch:#?}"
    );
}

#[test]
fn partial_and_complete_bit_slice_writes_track_coverage_mask() {
    let partial_assignment = analyze(
        "module top (output value[16]) {\n    always {\n        value[7:0] = 8d1\n    }\n}\n",
    );
    assert!(
        contains_code(&partial_assignment, "L0515"),
        "{partial_assignment:#?}"
    );
    let partial_mask = partial_assignment
        .iter()
        .find(|diagnostic| diagnostic.code == "L0515")
        .expect("partial-driver diagnostic");
    assert!(partial_mask.message.contains("0000000011111111"));

    let complete_slices = analyze(
        "module top (output value[16]) {\n    always {\n        value[7:0] = 8d1\n        value[15:8] = 8d2\n    }\n}\n",
    );
    assert!(
        !contains_code(&complete_slices, "L0515"),
        "{complete_slices:#?}"
    );
    assert!(
        !contains_code(&complete_slices, "L0513"),
        "{complete_slices:#?}"
    );
}

#[test]
fn reading_unwritten_bit_slice_reports_l0514() {
    let partial_read = analyze(
        "module top (output result[8]) {\n    sig value[16]\n    always {\n        value[7:0] = 8d1\n        result = value[15:8]\n    }\n}\n",
    );
    assert!(contains_code(&partial_read, "L0514"), "{partial_read:#?}");
}

#[test]
fn partial_struct_member_write_reports_l0515_and_l0514() {
    let struct_member_flow = analyze(
        "module top (output o) {\n    struct color { red[8], green[8] }\n    sig colors[2]<color>\n    always {\n        colors[1].red = 8d1\n        o = colors[1].green[0]\n    }\n}\n",
    );
    assert!(
        contains_code(&struct_member_flow, "L0515"),
        "{struct_member_flow:#?}"
    );
    assert!(
        contains_code(&struct_member_flow, "L0514"),
        "{struct_member_flow:#?}"
    );
}

#[test]
fn dynamic_index_write_without_default_reports_latch() {
    let dynamic_index = analyze(
        "module top (input index[3]) {\n    sig value[8]\n    always { value[index] = 1; }\n}\n",
    );
    assert!(contains_code(&dynamic_index, "L0513"), "{dynamic_index:#?}");
}

#[test]
fn repeat_loop_covering_all_bits_avoids_partial_driver_and_latch() {
    let repeat_coverage = analyze(
        "module top (output value[4]) {\n    always {\n        repeat(i, 4) {\n            value[i] = 1\n        }\n    }\n}\n",
    );
    assert!(
        !contains_code(&repeat_coverage, "L0515"),
        "{repeat_coverage:#?}"
    );
    assert!(
        !contains_code(&repeat_coverage, "L0513"),
        "{repeat_coverage:#?}"
    );
}

#[test]
fn high_z_assignment_to_internal_signal_is_allowed() {
    let internal_high_impedance = analyze(
        "module top (output o) {\n    sig internal\n    always {\n        internal = 1bz\n        o = internal\n    }\n}\n",
    );
    assert!(
        internal_high_impedance.is_empty(),
        "{internal_high_impedance:#?}"
    );
}

#[test]
fn widening_input_port_connection_does_not_report_l0201() {
    let port_width_mismatch = analyze(
        "module child (input data[8]) {}\nmodule top (input data[4]) {\n    child c (.data(data))\n}\n",
    );
    assert!(!contains_code(&port_width_mismatch, "L0201"));
}

#[test]
fn invalid_global_enum_struct_and_declaration_names_report_case_and_duplicate_errors() {
    let names = analyze(
        "global lowerGlobal {\n    const A = 1\n}\nglobal UPPER {\n    const A = 1\n}\nglobal GoodGlobal {\n    const bad = 1\n}\nmodule top (output o) {\n    enum states { IDLE }\n    enum States { idle }\n    struct Color { R[8] }\n    struct color { r[8], r[8] }\n    const BadConst = 1\n    sig Bad\n    dff BadDff (.clk(o))\n    always {\n        o = 0\n    }\n}\n",
    );
    assert!(contains_code(&names, "L0104"), "{names:#?}");
    assert!(contains_code(&names, "L0301"), "{names:#?}");
    assert!(contains_code(&names, "L0302"), "{names:#?}");
}

#[test]
fn local_enum_variants_and_width_resolve_in_dff_and_case() {
    let enum_uses = analyze(
        "module top (input clk, output o[2]) {\n    enum States { IDLE, RUN, STOP }\n    dff state[$width(States)] (#INIT(States.RUN), .clk(clk))\n    always {\n        case (state.q) {\n            States.IDLE: state.d = States.RUN\n            States.RUN: state.d = States.STOP\n            default: state.d = States.IDLE\n        }\n        o = state.q;\n    }\n}\n",
    );
    assert!(!contains_code(&enum_uses, "L0110"), "{enum_uses:#?}");
}

#[test]
fn struct_array_member_selections_preserve_member_widths() {
    let struct_array = analyze(
        "module top (output o, output p[8]) {\n    struct color { r[8], g[8], b[8] }\n    sig colors[16]<color>\n    always {\n        o = colors[2].g[0]\n        p = colors[9].r\n    }\n}\n",
    );
    assert!(!contains_code(&struct_array, "L0201"), "{struct_array:#?}");
}

#[test]
fn struct_literal_missing_member_reports_l0201() {
    let missing_member = analyze(
        "module top (output o[24]) {\n    struct color { red[8], green[8], blue[8] }\n    const GOLD = <color>(.red(250), .green(172))\n    always { o = $flatten(GOLD); }\n}\n",
    );
    assert!(
        contains_code(&missing_member, "L0201"),
        "{missing_member:#?}"
    );
}

#[test]
fn flatten_uses_systemverilog_packed_struct_member_order() {
    let mut scope = Scope::default();
    scope.add_struct(StructType {
        id: 1,
        name: "color".to_owned(),
        members: vec![
            StructMember {
                name: "red".to_owned(),
                width: Width::Bits(8),
                signed: false,
                scalar: None,
            },
            StructMember {
                name: "green".to_owned(),
                width: Width::Bits(8),
                signed: false,
                scalar: None,
            },
        ],
    });

    let (flat, diagnostics) =
        evaluate_in_scope("$flatten(<color>(.red(8d1), .green(8d2)))", &scope);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(flat.width(), Width::Bits(16));
    assert_eq!(integer(&flat), BigInt::from(0x0102));

    let (flat_array, diagnostics) = evaluate_in_scope(
        "$flatten({<color>(.red(8d1), .green(8d2)), <color>(.red(8d3), .green(8d4))})",
        &scope,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(flat_array.width(), Width::Bits(32));
    assert_eq!(integer(&flat_array), BigInt::from(0x01020304u32));
}

#[test]
fn duplicate_case_value_reports_l0310() {
    let duplicate_case = analyze(
        "module top (output o) {\n    always {\n        case (1) {\n            0: o = 0\n            0: o = 1;\n        }\n    }\n}\n",
    );
    assert!(
        contains_code(&duplicate_case, "L0310"),
        "{duplicate_case:#?}"
    );
}

#[test]
fn nonconstant_repeat_count_reports_l0202() {
    let nonconstant_repeat = analyze(
        "module top (input count, output o) {\n    always {\n        repeat(i, count) { o = i; }\n    }\n}\n",
    );
    assert!(
        contains_code(&nonconstant_repeat, "L0202"),
        "{nonconstant_repeat:#?}"
    );
}

#[test]
fn nonconstant_duplication_count_reports_l0202() {
    let nonconstant_duplication = analyze(
        "module top (input a[4], input count[2], output o[8]) {\n    always { o = count x{a}; }\n}\n",
    );
    assert!(
        contains_code(&nonconstant_duplication, "L0202"),
        "{nonconstant_duplication:#?}"
    );
}

#[test]
fn reversed_range_and_out_of_bounds_negative_index_report_l0203() {
    let reversed_range =
        analyze("module top (input a[8], output o[4]) {\n    always { o = a[0:3]; }\n}\n");
    assert!(
        contains_code(&reversed_range, "L0203"),
        "{reversed_range:#?}"
    );

    let negative_index =
        analyze("module top (input a[8], output o) {\n    always { o = a[-9]; }\n}\n");
    assert!(
        contains_code(&negative_index, "L0203"),
        "{negative_index:#?}"
    );
}

#[test]
fn dynamic_fixed_width_selector_size_reports_l0202() {
    let dynamic_fixed_width = analyze(
        "module top (input a[8], input size[3], output o[3]) {\n    always { o = a[0+:size]; }\n}\n",
    );
    assert!(
        contains_code(&dynamic_fixed_width, "L0202"),
        "{dynamic_fixed_width:#?}"
    );
}

#[test]
fn negate_and_shift_reject_multidimensional_operands() {
    let dimensions = analyze(
        "module top (input a[2][4], input b[2][4], output o[2][4], output p[8]) {\n    always {\n        o = -a\n        p = a >> b;\n    }\n}\n",
    );
    assert!(contains_code(&dimensions, "L0201"), "{dimensions:#?}");
}

#[test]
fn testbench_constructs_keep_the_unsupported_reference_diagnostic() {
    let source = "testbench tb {\n    sig clk\n    test t { clk = 0 }\n}\n";
    let db = AnalysisDatabase::default();
    let file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("reference_testbench.luc"),
        source.to_owned(),
    );
    let diagnostics = project_diagnostics(
        &db,
        Project::new(&db, vec![file], Vec::new(), Vec::new(), None),
    );
    assert!(contains_code(&diagnostics, "L0002"), "{diagnostics:#?}");
}

#[test]
fn signed_decimal_literal_truncation_warning_accounts_for_sign_bit() {
    let truncated =
        analyze("module top (signed output o[4]) {\n    always {\n        o = 4sd8\n    }\n}\n");
    assert!(
        truncated.iter().any(|d| d.code == "L0205"),
        "expected WIDTH_TRUNCATION (L0205) for 4sd8, got: {truncated:#?}"
    );

    let exact =
        analyze("module top (signed output o[5]) {\n    always {\n        o = 5sd8\n    }\n}\n");
    assert!(
        exact.iter().all(|d| d.code != "L0205"),
        "unexpected WIDTH_TRUNCATION for 5sd8: {exact:#?}"
    );
}
