use lucid_syntax::{SyntaxKind as K, ast, lex, parse};

fn valid(source: &str) -> lucid_syntax::Parse {
    let parsed = parse(source);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    parsed
}

fn count(source: &str, kind: K) -> usize {
    valid(source)
        .syntax_node()
        .descendants()
        .filter(|node| node.kind() == kind)
        .count()
}

#[test]
fn modules_parameters_and_ports_follow_reference_forms() {
    let source = "module child #(DEFAULTED = 8d8, REQUIRED ~ 8d4 : REQUIRED > 0, UNCONSTRAINED) (signed input data[8], inout bus, output result) {}\n";
    let parsed = valid(source);
    let module = parsed
        .tree()
        .items()
        .find_map(|item| match item {
            ast::Item::Module(module) => Some(module),
            ast::Item::Global(_) => None,
        })
        .unwrap();
    assert_eq!(module.param_list().unwrap().params().count(), 3);
    assert_eq!(module.port_list().unwrap().ports().count(), 3);
    assert_eq!(count(source, K::PARAM_DEFAULT), 2);
    assert_eq!(count(source, K::PARAM_CONSTRAINT), 1);
    assert_eq!(count(source, K::PORT_DIRECTION), 3);
    assert_eq!(count(source, K::SIGNAL_WIDTH), 3);
}

#[test]
fn module_instances_and_nested_connection_blocks_parse() {
    let source = "module child #(P = 8d0) (input i, output o[2]) {}\nmodule parent (input i, output o[2][4]) {\n    #P(4) {\n        child from_block[4] (.i(i))\n        .clk(i) {\n            .rst(i) { dff nested; }\n        }\n    }\n    child explicit[4] (#P({8d0, 8d1, 8d2, 8d3}), .i(i))\n}\n";
    let parsed = valid(source);
    assert_eq!(count(source, K::MODULE_INST), 2);
    assert_eq!(count(source, K::ASSIGN_BLOCK), 3);
    assert_eq!(count(source, K::PARAM_CON), 2);
    assert_eq!(count(source, K::SIG_CON), 4);
    assert!(
        parsed
            .syntax_node()
            .descendants()
            .any(|node| node.kind() == K::DFF_DEC)
    );
}

#[test]
fn globals_struct_sizing_and_struct_literals_parse() {
    let source = "global G {\n    const CLK_FREQ = 100000000\n    enum States { IDLE, RUN }\n    struct color { red[8], green[8] }\n    struct s { value[4] }\n}\nmodule types () {\n    struct color { red[8], green[8] }\n    sig colors[16]<color>\n    sig external <G.s>\n    const COLOR = <color>(.red(8d1), .green(8d2))\n}\n";
    valid(source);
    assert_eq!(count(source, K::GLOBAL), 1);
    assert_eq!(count(source, K::CONST_DEC), 2);
    assert_eq!(count(source, K::ENUM_DEC), 1);
    assert_eq!(count(source, K::STRUCT_DEC), 3);
    assert_eq!(count(source, K::STRUCT_CONST), 1);
    assert_eq!(count(source, K::STRUCT_MEMBER_CONST), 2);
    assert_eq!(count(source, K::STRUCT_TYPE), 3);
    assert_eq!(count(source, K::ARRAY_SIZE), 6);
}

#[test]
fn always_if_case_repeat_and_statement_terminators_parse() {
    let source = "module statements (input a, input b, output o) {\n    always {\n        o = 0;\n        if (a) o = 1; else if (b) { o = 0; } else o = 1;\n        case (a) {\n            0: o = 0;\n            default: o = 1;\n        }\n        repeat(3) { o = 0; }\n        repeat(i, 3) { o = i; }\n        repeat(i, 0, 3) { o = i; }\n        repeat(i, 0, 3, 1) { o = i; }\n    }\n}\n";
    valid(source);
    assert_eq!(count(source, K::IF_STAT), 2);
    assert_eq!(count(source, K::ELSE_STAT), 2);
    assert_eq!(count(source, K::CASE_STAT), 1);
    assert_eq!(count(source, K::CASE_ELEM), 2);
    assert_eq!(count(source, K::REPEAT_STAT), 4);
}

#[test]
fn selectors_operators_builders_and_real_function_arguments_parse() {
    let source = "module expressions (input a[8], input b[8], output o[8]) {\n    const INDEX = a[-1]\n    const RANGE = a[1:0]\n    const PLUS = a[1+:2]\n    const MINUS = a[2-:2]\n    const NEGATIVE_RANGE = a[-1:0]\n    const OPS = -a[0] + ~b[0] * !a[1] / b[1] << 1 >>> 1 <<< 1 >> 1 & b[2] ^ a[2] | b[3] < a[3] <= b[4] > a[4] >= b[5] == a[5] != b[6] && a[6] || b[7] ? a[0] : b[0]\n    const CONCAT = c{4b1111, 4b0000}\n    const DUP = 3x{2b11}\n    const ARRAY = {2d2, 2d1, 2d0}\n    const FIXED = $fixed_point(3.14, 8, 4)\n    const STRUCT = <color>(.red(8d1))\n    always { o = CONCAT; }\n}\n";
    valid(source);
    assert!(count(source, K::ARRAY_INDEX) >= 15);
    assert_eq!(count(source, K::BIT_SELECTOR_CONST), 2);
    assert_eq!(count(source, K::BIT_SELECTOR_FIX_WIDTH), 2);
    assert_eq!(count(source, K::BIN_EXPR), 18);
    assert_eq!(count(source, K::CONCAT_EXPR), 1);
    assert_eq!(count(source, K::DUP_EXPR), 1);
    assert_eq!(count(source, K::ARRAY_EXPR), 1);
    assert_eq!(count(source, K::FUNCTION_CALL), 1);
    assert_eq!(count(source, K::STRUCT_CONST), 1);
}

#[test]
fn lexer_and_parser_keep_reference_literals_strings_and_comments() {
    let source = "module literals () {\n    // line comment\n    const XZ = 8b10_xz\n    const STRING_VALUE = \"Lucid\"\n    /* block comment\n       spans lines */\n    const REAL_VALUE = $fixed_point(1.25, 8, 4)\n}\n";
    valid(source);
    let tokens: Vec<_> = lex(source).into_iter().map(|token| token.kind).collect();
    assert!(tokens.contains(&K::BIN));
    assert!(tokens.contains(&K::STRING));
    assert!(tokens.contains(&K::REAL));
    assert!(tokens.contains(&K::COMMENT));
    assert!(tokens.contains(&K::BLOCK_COMMENT));
}

#[test]
fn unsupported_testbench_test_and_function_forms_are_reported() {
    let testbench = parse("testbench tb {}\n");
    assert_eq!(testbench.errors().len(), 1);
    assert!(
        testbench.errors()[0]
            .message
            .contains("testbenches are not supported")
    );

    for (source, message) in [
        (
            "module m () {\n    test run {}\n}\n",
            "test blocks are not supported",
        ),
        (
            "module m () {\n    fun helper() {}\n}\n",
            "fun blocks are not supported",
        ),
    ] {
        let parsed = parse(source);
        assert!(
            parsed
                .errors()
                .iter()
                .any(|error| error.message.contains(message)),
            "{}",
            parsed.debug_tree()
        );
    }
}

#[test]
fn a_single_line_assignment_block_requires_a_statement_terminator() {
    let parsed = parse("module m (output o) { always { o = 0 } }\n");
    assert!(
        parsed
            .errors()
            .iter()
            .any(|error| error.message == "expected newline or ';'"),
        "{}",
        parsed.debug_tree()
    );
}
