use std::collections::HashMap;

use alchitry_diagnostics::Severity;
use lucid_analysis::{
    eval::{EvalDiagnostic, EvalScope, Evaluator},
    value::{Bit, BitList, Constness, ExprInfo, StructMember, StructType, Value, Width},
};
use lucid_syntax::{ast, parse};
use num_bigint::BigInt;

#[derive(Default)]
struct TestScope {
    signals: HashMap<Vec<String>, ExprInfo>,
    structs: HashMap<Vec<String>, StructType>,
}

impl EvalScope for TestScope {
    fn resolve_signal(&self, path: &[String]) -> Option<ExprInfo> {
        self.signals.get(path).cloned()
    }

    fn resolve_struct(&self, path: &[String]) -> Option<StructType> {
        self.structs.get(path).cloned()
    }

    fn struct_type(&self, id: u32) -> Option<StructType> {
        self.structs.values().find(|ty| ty.id == id).cloned()
    }
}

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

fn evaluate(source: &str, scope: &TestScope) -> (ExprInfo, Vec<EvalDiagnostic>) {
    let expression = expression(source);
    let mut diagnostics = Vec::new();
    let value = Evaluator::new(scope, &mut diagnostics).evaluate(&expression);
    (value, diagnostics)
}

fn number(source: &str) -> (ExprInfo, Vec<EvalDiagnostic>) {
    evaluate(source, &TestScope::default())
}

fn bigint(value: &ExprInfo) -> Option<BigInt> {
    value.value.to_bigint(false)
}

#[test]
fn arithmetic_width_and_value_rules_match_lucid_expression_sizing() {
    let (sum, errors) = number("8d5 + 8d3");
    assert!(errors.is_empty());
    assert_eq!(sum.width(), Width::Bits(9));
    assert_eq!(bigint(&sum), Some(BigInt::from(8)));

    let (product, errors) = number("4d5 * 4d3");
    assert!(errors.is_empty());
    assert_eq!(product.width(), Width::Bits(8));
    assert_eq!(bigint(&product), Some(BigInt::from(15)));

    let (shift, errors) = number("4d5 << 3");
    assert!(errors.is_empty());
    assert_eq!(shift.width(), Width::Bits(7));
    assert_eq!(bigint(&shift), Some(BigInt::from(40)));

    let (negative, errors) = number("-1");
    assert!(errors.is_empty());
    assert_eq!(negative.width(), Width::Bits(1));
    assert_eq!(negative.value.integer(), Some(BigInt::from(-1)));
}

#[test]
fn hex_literal_width_warnings_only_report_changed_values() {
    for source in ["7h00", "7h7F"] {
        let (_, diagnostics) = number(source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:#?}");
    }

    for source in ["7hFF", "4h1F", "7hx0"] {
        let (_, diagnostics) = number(source);
        assert_eq!(diagnostics.len(), 1, "{source}: {diagnostics:#?}");
        assert_eq!(diagnostics[0].severity, Severity::Warning);
        assert_eq!(diagnostics[0].code, "L0205");
    }
}

#[test]
fn ternary_signedness_requires_both_branches_to_be_signed() {
    let signed = ExprInfo::new(
        Value::Bits(BitList::from_bigint(&BigInt::from(-3), 4, true)),
        Constness::Dynamic,
    );
    let unsigned = ExprInfo::new(
        Value::Bits(BitList::from_bigint(&BigInt::from(1), 5, false)),
        Constness::Dynamic,
    );
    let mut scope = TestScope::default();
    scope.signals.insert(vec!["s".to_owned()], signed.clone());
    scope.signals.insert(vec!["u".to_owned()], unsigned.clone());
    scope.signals.insert(
        vec!["sel".to_owned()],
        ExprInfo::new(
            Value::Bits(BitList::from_bigint(&BigInt::from(1), 1, false)),
            Constness::Dynamic,
        ),
    );

    let (mixed, errors) = evaluate("sel ? s : u", &scope);
    assert!(errors.is_empty());
    assert_eq!(mixed.width(), Width::Bits(5));
    assert_eq!(mixed.value.integer(), Some(BigInt::from(13)));
    let Value::Bits(mixed_bits) = mixed.value else {
        panic!("mixed ternary should produce bits");
    };
    assert!(!mixed_bits.signed);

    scope.signals.insert(
        vec!["t".to_owned()],
        ExprInfo::new(
            Value::Bits(BitList::from_bigint(&BigInt::from(1), 5, true)),
            Constness::Dynamic,
        ),
    );
    let (both_signed, errors) = evaluate("sel ? s : t", &scope);
    assert!(errors.is_empty());
    assert_eq!(both_signed.width(), Width::Bits(5));
    assert_eq!(both_signed.value.integer(), Some(BigInt::from(-3)));
    let Value::Bits(signed_bits) = both_signed.value else {
        panic!("signed ternary should produce bits");
    };
    assert!(signed_bits.signed);
}

#[test]
fn concat_dup_and_array_expressions_preserve_dimensions_and_order() {
    let (concat, errors) = number("c{2b10, 2b01}");
    assert!(errors.is_empty());
    assert_eq!(concat.width(), Width::Bits(4));
    assert_eq!(bigint(&concat), Some(BigInt::from(9)));

    let (dup, errors) = number("2x{2b10}");
    assert!(errors.is_empty());
    assert_eq!(dup.width(), Width::Bits(4));
    assert_eq!(bigint(&dup), Some(BigInt::from(10)));

    let (array, errors) = number("{2b10, 2b01}");
    assert!(errors.is_empty());
    assert_eq!(array.width(), Width::Array(2, Box::new(Width::Bits(2))));
}

#[test]
fn math_builtins_evaluate_clog2_pow_and_cdiv() {
    let (clog2, errors) = number("$clog2(8d8)");
    assert!(errors.is_empty());
    assert_eq!(bigint(&clog2), Some(BigInt::from(3)));
    assert_eq!(clog2.constness, Constness::Known);

    let (power, errors) = number("$pow(8d2, 8d8)");
    assert!(errors.is_empty());
    assert_eq!(bigint(&power), Some(BigInt::from(256)));

    let (ceiling, errors) = number("$cdiv(8d7, 8d3)");
    assert!(errors.is_empty());
    assert_eq!(bigint(&ceiling), Some(BigInt::from(3)));
}

#[test]
fn shape_builtins_evaluate_resize_reverse_build_and_flatten() {
    let (resized, errors) = number("$resize(8d15, 8d3)");
    assert!(errors.is_empty());
    assert_eq!(resized.width(), Width::Bits(3));
    assert_eq!(bigint(&resized), Some(BigInt::from(7)));
    assert_eq!(resized.constness, Constness::Constant);

    let (reverse, errors) = number("$reverse(4b1000)");
    assert!(errors.is_empty());
    assert_eq!(bigint(&reverse), Some(BigInt::from(1)));

    let (built_1d, errors) = number("$build(b111000, 2)");
    assert!(errors.is_empty());
    assert_eq!(built_1d.width(), Width::Array(2, Box::new(Width::Bits(3))));

    let (built, errors) = number("$build(8b10110010, 2, 4)");
    assert!(errors.is_empty());
    assert_eq!(
        built.width(),
        Width::Array(2, Box::new(Width::Array(4, Box::new(Width::Bits(1)))))
    );
    assert_eq!(built.constness, Constness::Constant);

    let (flattened, errors) = number("$flatten({2b10, 2b01})");
    assert!(errors.is_empty());
    assert_eq!(flattened.width(), Width::Bits(4));
    // The last array-builder element is index 0, so it occupies the low bits (4b10_01).
    assert_eq!(bigint(&flattened), Some(BigInt::from(9)));
}

#[test]
fn width_builtin_evaluates_single_and_deprecated_dimensional_forms() {
    let (width, errors) = number("$width(8d15)");
    assert!(errors.is_empty());
    assert_eq!(bigint(&width), Some(BigInt::from(8)));

    let (duplicated, errors) = number("$width(8d4)x{2b10}");
    assert!(errors.is_empty());
    assert_eq!(duplicated.width(), Width::Bits(16));
    assert_eq!(duplicated.constness, Constness::Known);

    let (dimension, errors) = number("$width({2b10, 2b01}, 0)");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].severity, Severity::Warning);
    assert_eq!(errors[0].code, "L0206");
    assert_eq!(bigint(&dimension), Some(BigInt::from(2)));
}

#[test]
fn fixed_point_builtins_round_and_warn_on_overflow() {
    // Labs: the second argument is the total width.
    let (fixed, errors) = number("$fixed_point(1.5, 8, 4)");
    assert!(errors.is_empty());
    assert_eq!(fixed.width(), Width::Bits(8));
    assert_eq!(bigint(&fixed), Some(BigInt::from(24)));

    let (ceiling, _) = number("$c_fixed_point(1.03, 8, 2)");
    assert_eq!(bigint(&ceiling), Some(BigInt::from(5)));

    let (floor, _) = number("$f_fixed_point(1.97, 8, 2)");
    assert_eq!(bigint(&floor), Some(BigInt::from(7)));

    let (tie, errors) = number("$fixed_point(-0.625, 8, 2)");
    assert!(errors.is_empty());
    assert_eq!(tie.value.integer(), Some(BigInt::from(-2)));

    let (truncated, errors) = number("$fixed_point(1.5, 4, 4)");
    assert_eq!(errors.len(), 1, "values that do not fit warn as in Labs");
    assert_eq!(truncated.width(), Width::Bits(4));
}

#[test]
fn is_sim_evaluates_to_fixed_zero() {
    let (is_sim, errors) = number("$is_sim()");
    assert!(errors.is_empty());
    assert_eq!(is_sim.constness, Constness::Fixed);
    assert_eq!(bigint(&is_sim), Some(BigInt::from(0)));
}

#[test]
fn is_sim_evaluates_to_fixed_one_in_simulation_scope() {
    let scope = lucid_analysis::Scope::default().with_simulation(true);
    let mut diagnostics = Vec::new();
    let is_sim = Evaluator::new(&scope, &mut diagnostics).evaluate(&expression("$is_sim()"));
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(is_sim.constness, Constness::Fixed);
    assert_eq!(bigint(&is_sim), Some(BigInt::from(1)));

    let ternary =
        Evaluator::new(&scope, &mut diagnostics).evaluate(&expression("$is_sim() ? 3 : 8"));
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(ternary.constness, Constness::Fixed);
    assert_eq!(bigint(&ternary), Some(BigInt::from(3)));
}

#[test]
fn array_string_and_array_concat_preserve_lsb_at_last_element() {
    let element = |info: &ExprInfo, index: usize| match &info.value {
        Value::Array(values) => values[index].to_bigint(false),
        _ => None,
    };
    let (array, errors) = number("{2b10, 2b01}");
    assert!(errors.is_empty());
    assert_eq!(element(&array, 0), Some(BigInt::from(1)));
    assert_eq!(element(&array, 1), Some(BigInt::from(2)));

    let (characters, errors) = number("\"ab\"");
    assert!(errors.is_empty());
    assert_eq!(element(&characters, 0), Some(BigInt::from(u32::from(b'b'))));

    let (joined, errors) = number("c{{2b11}, {2b10, 2b01}}");
    assert!(errors.is_empty());
    assert_eq!(element(&joined, 0), Some(BigInt::from(1)));
    assert_eq!(element(&joined, 2), Some(BigInt::from(3)));
}

#[test]
fn builtin_wrong_arg_count_poisons_result() {
    let (bad_clog2, diagnostics) = number("$clog2(8d1, 8d2)");
    assert!(bad_clog2.is_poisoned());
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].code, "L0204");
}

#[test]
fn zero_duplication_count_poisons_result() {
    let (bad_dup, diagnostics) = number("0x{1b1}");
    assert!(bad_dup.is_poisoned());
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].code, "L0202");
}

#[test]
fn selection_checks_bit_and_array_bounds_and_fixed_width_ranges() {
    let mut scope = TestScope::default();
    scope.signals.insert(
        vec!["data".to_owned()],
        ExprInfo::new(
            Value::Bits(BitList::new(vec![Bit::B0; 8], false)),
            Constness::Dynamic,
        ),
    );
    scope.signals.insert(
        vec!["matrix".to_owned()],
        ExprInfo::new(
            Value::Array(vec![
                Value::Bits(BitList::new(vec![Bit::B0; 4], false)),
                Value::Bits(BitList::new(vec![Bit::B1; 4], false)),
            ]),
            Constness::Dynamic,
        ),
    );

    let (out_of_range, diagnostics) = evaluate("data[8]", &scope);
    assert!(out_of_range.is_poisoned());
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].code, "L0203");

    let (fixed_width, diagnostics) = evaluate("data[3+:6]", &scope);
    assert!(fixed_width.is_poisoned());
    assert_eq!(diagnostics.len(), 1);

    let (last_bit, diagnostics) = evaluate("data[-1]", &scope);
    assert!(diagnostics.is_empty());
    assert_eq!(last_bit.width(), Width::Bits(1));

    let (last_n_bits, diagnostics) = evaluate("data[-1-:4]", &scope);
    assert!(diagnostics.is_empty());
    assert_eq!(last_n_bits.width(), Width::Bits(4));

    let (negative_range, diagnostics) = evaluate("data[-2:0]", &scope);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(negative_range.width(), Width::Bits(7));

    let (element, diagnostics) = evaluate("matrix[1]", &scope);
    assert!(diagnostics.is_empty());
    assert_eq!(element.width(), Width::Bits(4));
    assert_eq!(element.constness, Constness::Dynamic);
}

#[test]
fn dynamic_selection_keeps_known_result_width_and_constantness() {
    let mut scope = TestScope::default();
    scope.signals.insert(
        vec!["data".to_owned()],
        ExprInfo::new(
            Value::Bits(BitList::new(vec![Bit::Bx; 16], false)),
            Constness::Dynamic,
        ),
    );
    scope.signals.insert(
        vec!["index".to_owned()],
        ExprInfo::new(
            Value::Bits(BitList::new(vec![Bit::Bx; 4], false)),
            Constness::Dynamic,
        ),
    );

    let (selected, diagnostics) = evaluate("data[index+:4]", &scope);
    assert!(diagnostics.is_empty());
    assert_eq!(selected.width(), Width::Bits(4));
    assert_eq!(selected.constness, Constness::Dynamic);
}

#[test]
fn unknown_fixed_parameters_preserve_width_without_cascading_errors() {
    let mut scope = TestScope::default();
    scope.signals.insert(
        vec!["data".to_owned()],
        ExprInfo::new(
            Value::Bits(BitList::new(vec![Bit::Bx; 8], false)),
            Constness::Dynamic,
        ),
    );
    scope.signals.insert(
        vec!["index".to_owned()],
        ExprInfo::undefined(Width::UnknownBits, Constness::Fixed),
    );

    let (selected, diagnostics) = evaluate("data[index]", &scope);
    assert!(diagnostics.is_empty());
    assert_eq!(selected.width(), Width::Bits(1));
    assert!(matches!(selected.value, Value::Undefined(_)));

    let (resized, diagnostics) = evaluate("$resize(data, index)", &scope);
    assert!(diagnostics.is_empty());
    assert!(matches!(resized.value, Value::Undefined(Width::Unknown)));
}

#[test]
fn division_warnings_are_limited_to_dynamic_non_power_of_two_division() {
    let (constant, diagnostics) = number("8d7 / 8d3");
    assert!(diagnostics.is_empty());
    assert_eq!(bigint(&constant), Some(BigInt::from(2)));

    let mut scope = TestScope::default();
    for (name, value) in [("left", 7), ("right", 3)] {
        scope.signals.insert(
            vec![name.to_owned()],
            ExprInfo::new(
                Value::Bits(BitList::from_bigint(&BigInt::from(value), 8, false)),
                Constness::Dynamic,
            ),
        );
    }
    let (dynamic, diagnostics) = evaluate("left / right", &scope);
    assert_eq!(dynamic.constness, Constness::Dynamic);
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        diagnostics[0].severity,
        alchitry_diagnostics::Severity::Warning
    );
}

#[test]
fn division_by_zero_and_unknown_bits_produce_x() {
    let (div_zero, diagnostics) = number("8d7 / 8d0");
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(
        div_zero.value,
        Value::Bits(BitList::new(vec![Bit::Bx; 8], false))
    );

    let (add_x, diagnostics) = number("4b10x1 + 4d1");
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(
        add_x.value,
        Value::Bits(BitList::new(vec![Bit::Bx; 5], false))
    );

    let (eq_z, diagnostics) = number("4b10z1 == 4b1011");
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(eq_z.value, Value::Bits(BitList::new(vec![Bit::Bx], false)));
}

#[test]
fn shift_checks_negative_overflow_and_dynamic_vs_constant_width() {
    let (neg, diagnostics) = number("8d1 << -1");
    assert!(neg.is_poisoned());
    assert_eq!(diagnostics[0].code, "L0202");

    let (too_big, diagnostics) = number("8d1 << 64d5000000000");
    assert!(too_big.is_poisoned());
    assert_eq!(diagnostics[0].code, "L0202");

    let mut scope = TestScope::default();
    scope.signals.insert(
        vec!["amt".to_owned()],
        ExprInfo::new(
            Value::Bits(BitList::from_bigint(&BigInt::from(2), 4, false)),
            Constness::Dynamic,
        ),
    );
    let (dyn_shift, diagnostics) = evaluate("4d3 << amt", &scope);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(dyn_shift.width(), Width::Bits(4));

    let (const_shift, diagnostics) = number("4d3 << 2");
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(const_shift.width(), Width::Bits(6));

    scope.signals.insert(
        vec!["s4".to_owned()],
        ExprInfo::new(
            Value::Bits(BitList::new(vec![Bit::Bx; 4], true)),
            Constness::Dynamic,
        ),
    );
    scope.signals.insert(
        vec!["u4".to_owned()],
        ExprInfo::new(
            Value::Bits(BitList::new(vec![Bit::Bx; 4], false)),
            Constness::Dynamic,
        ),
    );
    for op in ["<<", ">>", "<<<", ">>>"] {
        let (signed_res, diagnostics) = evaluate(&format!("s4 {op} amt"), &scope);
        assert!(diagnostics.is_empty(), "{op}: {diagnostics:#?}");
        assert!(
            matches!(signed_res.value, Value::Bits(ref b) if b.signed),
            "expected `s4 {op} amt` to stay signed, got {:?}",
            signed_res.value
        );

        let (unsigned_res, diagnostics) = evaluate(&format!("u4 {op} amt"), &scope);
        assert!(diagnostics.is_empty(), "{op}: {diagnostics:#?}");
        assert!(
            matches!(unsigned_res.value, Value::Bits(ref b) if !b.signed),
            "expected `u4 {op} amt` to stay unsigned, got {:?}",
            unsigned_res.value
        );
    }
}

#[test]
fn bitwise_and_equality_work_on_arrays_and_structs() {
    let (arr_and, diagnostics) = number("{4b1100, 4b1010} & {4b1010, 4b0011}");
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(arr_and.width(), Width::Array(2, Box::new(Width::Bits(4))));

    let (arr_eq, diagnostics) = number("{4d1, 4d2} == {4d1, 4d2}");
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(bigint(&arr_eq), Some(BigInt::from(1)));

    let (arr_neq, diagnostics) = number("{4d1, 4d2} != {4d1, 4d3}");
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(bigint(&arr_neq), Some(BigInt::from(1)));

    let mut scope = TestScope::default();
    scope.structs.insert(
        vec!["pair".to_owned()],
        StructType {
            id: 1,
            name: "pair".to_owned(),
            members: vec![
                StructMember {
                    name: "a".to_owned(),
                    width: Width::Bits(4),
                    signed: false,
                    scalar: None,
                },
                StructMember {
                    name: "b".to_owned(),
                    width: Width::Bits(4),
                    signed: false,
                    scalar: None,
                },
            ],
        },
    );
    let (struct_eq, diagnostics) = evaluate(
        "<pair>(.a(4d1), .b(4d2)) == <pair>(.a(4d1), .b(4d2))",
        &scope,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(bigint(&struct_eq), Some(BigInt::from(1)));
}

#[test]
fn strings_reject_empty_and_unescape_sequences() {
    let (empty, diagnostics) = number("\"\"");
    assert!(empty.is_poisoned());
    assert_eq!(diagnostics[0].code, "L0202");

    let (escaped, diagnostics) = number("\"\\n\\r\\t\\\\\"");
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    let Value::Array(chars) = &escaped.value else {
        panic!("expected array");
    };
    let bytes: Vec<_> = chars
        .iter()
        .map(|v| v.to_bigint(false).unwrap().to_u32_digits().1[0] as u8)
        .collect();
    // Reversed order: last character is index 0
    assert_eq!(bytes, vec![b'\\', b'\t', b'\r', b'\n']);
}

#[test]
fn struct_const_and_member_selection_report_errors_and_truncation() {
    let mut scope = TestScope::default();
    scope.structs.insert(
        vec!["pair".to_owned()],
        StructType {
            id: 1,
            name: "pair".to_owned(),
            members: vec![StructMember {
                name: "a".to_owned(),
                width: Width::Bits(4),
                signed: false,
                scalar: None,
            }],
        },
    );
    scope.signals.insert(
        vec!["p".to_owned()],
        ExprInfo::undefined(Width::Struct(1), Constness::Dynamic),
    );
    scope.signals.insert(
        vec!["flat".to_owned()],
        ExprInfo::undefined(Width::Bits(4), Constness::Dynamic),
    );

    let (unknown_struct, diags) = evaluate("<missing>(.a(1))", &scope);
    assert!(unknown_struct.is_poisoned());
    assert_eq!(diags[0].code, "L0113");

    let (_, diags) = evaluate("<pair>(.a(4d1), .extra(4d2))", &scope);
    assert!(diags.iter().any(|d| d.code == "L0201"), "{diags:#?}");

    let (_, diags) = evaluate("<pair>(.a(8d255))", &scope);
    assert!(
        diags
            .iter()
            .any(|d| d.code == "L0205" && d.severity == Severity::Warning),
        "{diags:#?}"
    );

    let (bad_member, diags) = evaluate("p.nope", &scope);
    assert!(bad_member.is_poisoned());
    assert_eq!(diags[0].code, "L0114");

    let (non_struct, diags) = evaluate("flat.a", &scope);
    assert!(non_struct.is_poisoned());
    assert_eq!(diags[0].code, "L0201");
}

#[test]
fn builtin_error_paths_report_expected_diagnostics() {
    let (clog_zero, diags) = number("$clog2(0)");
    assert!(diags.is_empty());
    assert_eq!(bigint(&clog_zero), Some(BigInt::from(0)));

    let (clog_neg, diags) = number("$clog2(-1)");
    assert!(clog_neg.is_poisoned());
    assert_eq!(diags[0].code, "L0202");

    let (cdiv_zero, diags) = number("$cdiv(8, 0)");
    assert!(cdiv_zero.is_poisoned());
    assert_eq!(diags[0].code, "L0202");

    let (build_uneven, diags) = number("$build(7b1, 2)");
    assert!(build_uneven.is_poisoned());
    assert_eq!(diags[0].code, "L0204");

    let (build_zero, diags) = number("$build(8b1, 0)");
    assert!(build_zero.is_poisoned());
    assert_eq!(diags[0].code, "L0202");

    let (resize_zero, diags) = number("$resize(8d1, 0)");
    assert!(resize_zero.is_poisoned());
    assert_eq!(diags[0].code, "L0202");

    let (resize_arr, diags) = number("$resize({4d1, 4d2}, 4)");
    assert!(resize_arr.is_poisoned());
    assert_eq!(diags[0].code, "L0204");

    let (signed_arr, diags) = number("$signed({4d1, 4d2})");
    assert!(signed_arr.is_poisoned());
    assert_eq!(diags[0].code, "L0204");

    let (width_oob, diags) = number("$width(8d1, 2)");
    assert!(width_oob.is_poisoned());
    assert!(diags.iter().any(|d| d.code == "L0203"), "{diags:#?}");

    let (fp_zero_w, diags) = number("$fixed_point(1.5, 0, 0)");
    assert!(fp_zero_w.is_poisoned());
    assert_eq!(diags[0].code, "L0202");

    let (fp_bad_frac, diags) = number("$fixed_point(1.5, 4, 8)");
    assert!(fp_bad_frac.is_poisoned());
    assert_eq!(diags[0].code, "L0202");

    let mut scope = TestScope::default();
    scope.structs.insert(
        vec!["pair".to_owned()],
        StructType {
            id: 1,
            name: "pair".to_owned(),
            members: vec![StructMember {
                name: "a".to_owned(),
                width: Width::Bits(4),
                signed: false,
                scalar: None,
            }],
        },
    );
    let (rev_struct, diags) = evaluate("$reverse(<pair>(.a(4d1)))", &scope);
    assert!(rev_struct.is_poisoned());
    assert_eq!(diags[0].code, "L0204");
}

#[test]
fn array_slicing_supports_ranges_fixed_width_negative_indices_and_rejects_oob_or_zero() {
    let mut scope = TestScope::default();
    scope.signals.insert(
        vec!["arr".to_owned()],
        ExprInfo::new(
            Value::Array(vec![
                Value::Bits(BitList::from_bigint(&BigInt::from(10), 8, false)),
                Value::Bits(BitList::from_bigint(&BigInt::from(20), 8, false)),
                Value::Bits(BitList::from_bigint(&BigInt::from(30), 8, false)),
                Value::Bits(BitList::from_bigint(&BigInt::from(40), 8, false)),
            ]),
            Constness::Constant,
        ),
    );

    let (slice, diags) = evaluate("arr[2:1]", &scope);
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(slice.width(), Width::Array(2, Box::new(Width::Bits(8))));

    let (fixed, diags) = evaluate("arr[0+:2]", &scope);
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(fixed.width(), Width::Array(2, Box::new(Width::Bits(8))));

    let (last, diags) = evaluate("arr[-1]", &scope);
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(bigint(&last), Some(BigInt::from(40)));

    let (oob_neg, diags) = evaluate("arr[-5]", &scope);
    assert!(oob_neg.is_poisoned());
    assert_eq!(diags[0].code, "L0203");

    let (zero_size, diags) = evaluate("arr[0+:0]", &scope);
    assert!(zero_size.is_poisoned());
    assert!(
        diags.iter().any(|d| d.code == "L0202" || d.code == "L0203"),
        "{diags:#?}"
    );
}
