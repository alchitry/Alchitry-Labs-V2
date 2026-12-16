use std::collections::HashMap;

use alchitry_diagnostics::Severity;
use lucid_analysis::{
    eval::{EvalDiagnostic, EvalScope, Evaluator},
    value::{Bit, BitList, Constness, ExprInfo, StructType, Value, Width},
};
use lucid_syntax::{ast, parse};
use num_bigint::BigInt;
use rowan::TextRange;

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
fn builtins_evaluate_constant_math_width_and_shape() {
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

    let (resized, errors) = number("$resize(8d15, 8d3)");
    assert!(errors.is_empty());
    assert_eq!(resized.width(), Width::Bits(3));
    assert_eq!(bigint(&resized), Some(BigInt::from(7)));
    assert_eq!(resized.constness, Constness::Constant);

    let (width, errors) = number("$width(8d15)");
    assert!(errors.is_empty());
    assert_eq!(bigint(&width), Some(BigInt::from(8)));

    let (reverse, errors) = number("$reverse(4b1000)");
    assert!(errors.is_empty());
    assert_eq!(bigint(&reverse), Some(BigInt::from(1)));

    let (is_sim, errors) = number("$is_sim()");
    assert!(errors.is_empty());
    assert_eq!(is_sim.constness, Constness::Fixed);
    assert_eq!(bigint(&is_sim), Some(BigInt::from(0)));

    let (duplicated, errors) = number("$width(8d4)x{2b10}");
    assert!(errors.is_empty());
    assert_eq!(duplicated.width(), Width::Bits(16));
    assert_eq!(duplicated.constness, Constness::Known);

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

    let (dimension, errors) = number("$width({2b10, 2b01}, 0)");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].severity, Severity::Warning);
    assert_eq!(errors[0].code, "L0206");
    assert_eq!(bigint(&dimension), Some(BigInt::from(2)));
}

#[test]
fn evaluator_reports_invalid_function_arguments_and_suppresses_poison_cascades() {
    let (bad_clog2, diagnostics) = number("$clog2(8d1, 8d2)");
    assert!(bad_clog2.is_poisoned());
    assert_eq!(diagnostics.len(), 1);

    let (bad_dup, diagnostics) = number("0x{1b1}");
    assert!(bad_dup.is_poisoned());
    assert_eq!(diagnostics.len(), 1);

    let (bad_test_fn, diagnostics) = number("$tick()");
    assert!(bad_test_fn.is_poisoned());
    assert_eq!(diagnostics[0].code, "L0003");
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
fn missing_names_are_poison_and_unknown_dimensions_do_not_add_secondary_errors() {
    let (unresolved, diagnostics) = number("missing + 8d1");
    assert!(unresolved.is_poisoned());
    assert!(diagnostics.is_empty());
}

#[test]
fn parser_ranges_survive_expression_diagnostics() {
    let (value, diagnostics) = number("0x{1b1}");
    assert!(value.is_poisoned());
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.range != TextRange::empty(0.into()))
    );
}
