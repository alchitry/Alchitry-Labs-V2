mod common;

use common::{ExpressionCase, Input, assert_expression_result, check_expression_cases};

fn cases() -> Vec<ExpressionCase> {
    let values = [(13, 5, -3, -5, 1), (7, 3, -8, -16, 0), (0, 1, 6, 15, 1)];
    let expressions = [
        "a + b",
        "a + 1",
        "a - b",
        "a - 1",
        "a * b",
        "a * 2",
        "a / b",
        "s + 1",
        "s + t",
        "s - t",
        "s * t",
        "s / t",
        "s + a",
        "s - a",
        "s * a",
        "s & a",
        "a << 1",
        "a << b",
        "a >> 1",
        "a >>> 1",
        "s << 1",
        "s << 2",
        "s << b",
        "s >> 0",
        "s >> 1",
        "s >> b",
        "s >>> 1",
        "s >>> 2",
        "s >>> b",
        "s <<< 1",
        "s <<< 2",
        "(s << 1) < t",
        "(s << 1) + t",
        "(s >> 0) < t",
        "(s >> 1) + t",
        "(s >> b) + t",
        "(s >>> b) + t",
        "a & b",
        "a ^ b",
        "a | b",
        "~a",
        "~s",
        "-a",
        "-s",
        "!a",
        "|a",
        "&a",
        "^a",
        "a < b",
        "a > b",
        "a <= b",
        "s < t",
        "s == t",
        "s != a",
        "s >= a",
        "a == b",
        "a != b",
        "a && b",
        "a || b",
        "s && t",
        "s || t",
        "sel ? a : b",
        "sel ? a : (b + 1)",
        "sel ? s : t",
        "sel ? s : a",
        "sel ? a : s",
        "sel ? s : b",
        "sel ? b : t",
        "sel ? t : a",
        "sel ? (sel ? s : t) : a",
        "sel ? a : (sel ? s : t)",
        "(sel ? s : t) + a",
        "(sel ? s : a) + t",
        "sel ? $signed(a) : s",
        "sel ? -s : b",
        "(a + b) * 2",
        "a + (b << 2)",
        "c{a, b}",
        "c{s, a}",
        "2x{a}",
        "a[2]",
        "a[3:1]",
        "a[-1]",
        "a[-1-:2]",
        "$reverse(a)",
        "$flatten($build(a, 2))",
        "$signed(a)",
        "$unsigned(s)",
        "$resize(a, 7)",
        "$width(a)",
        "$clog2(8d17)",
        "$pow(3, 3)",
        "$cdiv(17, 5)",
        "$cdiv($signed(8d7), $signed(8d2))",
        "$cdiv($signed(-8d7), $signed(8d2))",
        "$cdiv($signed(-8d7), $signed(-8d2))",
        "$cdiv($signed(-8d7), 8d2)",
        "$is_sim()",
        "sd8",
        "sd1",
        "sd0",
        "4sb0010",
        "8shFF",
        "sb1011",
        "shF",
        "8shF",
        "-4sb1000",
        "-sb1",
        "s + sd8",
        "s < sb1011",
        "8shFF + s",
        "a & b == b",
        "&a | b[0]",
        "|a & b[0]",
    ];
    values
        .iter()
        .enumerate()
        .flat_map(|(variant, &(a, b, s, t, sel))| {
            expressions
                .iter()
                .enumerate()
                .map(move |(index, expression)| ExpressionCase {
                    name: format!("expr_case_{variant:02}_{index:03}"),
                    expression: (*expression).to_owned(),
                    inputs: vec![
                        Input::new("a", 4, false, a),
                        Input::new("b", 3, false, b),
                        Input::new("s", 4, true, s),
                        Input::new("t", 5, true, t),
                        Input::new("sel", 1, false, sel),
                    ],
                })
        })
        .collect()
}

#[test]
fn translated_expressions_match_lucid_values_and_systemverilog_context_widths() {
    let cases = cases();
    let results = check_expression_cases(&cases);
    assert_eq!(results.len(), cases.len());
    for (case, result) in cases.iter().zip(&results) {
        assert_expression_result(case, result);
    }
}

#[test]
fn dynamic_bit_and_part_selections_match_lucid_values_and_widths() {
    let values = [(0b1011, 0), (0b1011, 1), (0b1101, 2)];
    let expressions = ["a[b]", "a[b+:2]"];
    let cases: Vec<_> = values
        .iter()
        .enumerate()
        .flat_map(|(variant, &(a, b))| {
            expressions
                .iter()
                .enumerate()
                .map(move |(index, expression)| ExpressionCase {
                    name: format!("dyn_sel_{variant:02}_{index:02}"),
                    expression: (*expression).to_owned(),
                    inputs: vec![Input::new("a", 4, false, a), Input::known("b", 2, false, b)],
                })
        })
        .collect();
    let results = check_expression_cases(&cases);
    assert_eq!(results.len(), cases.len());
    for (case, result) in cases.iter().zip(&results) {
        assert_expression_result(case, result);
    }
}
