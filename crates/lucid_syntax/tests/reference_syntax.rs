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
            ast::Item::Global(_) | ast::Item::HlsModule(_) => None,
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
fn if_else_and_case_statements_parse() {
    let source = "module statements (input a, input b, output o) {\n    always {\n        o = 0;\n        if (a) o = 1; else if (b) { o = 0; } else o = 1;\n        case (a) {\n            0: o = 0;\n            default: o = 1;\n        }\n    }\n}\n";
    valid(source);
    assert_eq!(count(source, K::IF_STAT), 2);
    assert_eq!(count(source, K::ELSE_STAT), 2);
    assert_eq!(count(source, K::CASE_STAT), 1);
    assert_eq!(count(source, K::CASE_ELEM), 2);
}

#[test]
fn repeat_statement_arities_parse() {
    let source = "module repeats (output o) {\n    always {\n        repeat(3) { o = 0; }\n        repeat(i, 3) { o = i; }\n        repeat(i, 0, 3) { o = i; }\n        repeat(i, 0, 3, 1) { o = i; }\n    }\n}\n";
    valid(source);
    assert_eq!(count(source, K::REPEAT_STAT), 4);
}

#[test]
fn negative_and_fixed_width_selectors_parse() {
    let source = "module selectors (input a[8]) {\n    const INDEX = a[-1]\n    const RANGE = a[1:0]\n    const PLUS = a[1+:2]\n    const MINUS = a[2-:2]\n    const NEGATIVE_RANGE = a[-1:0]\n}\n";
    valid(source);
    assert_eq!(count(source, K::ARRAY_INDEX), 1);
    assert_eq!(count(source, K::BIT_SELECTOR_CONST), 2);
    assert_eq!(count(source, K::BIT_SELECTOR_FIX_WIDTH), 2);
}

#[test]
fn all_binary_and_prefix_operators_parse() {
    let source = "module operators (input a[8], input b[8]) {\n    const OPS = -a[0] + ~b[0] * !a[1] / b[1] << 1 >>> 1 <<< 1 >> 1 & b[2] ^ a[2] | b[3] < a[3] <= b[4] > a[4] >= b[5] == a[5] != b[6] && a[6] || b[7] ? a[0] : b[0]\n}\n";
    valid(source);
    assert_eq!(count(source, K::BIN_EXPR), 18);
    assert_eq!(count(source, K::PREFIX_EXPR), 3);
    assert_eq!(count(source, K::TERNARY_EXPR), 1);
}

#[test]
fn builders_struct_literals_and_real_function_args_parse() {
    let source = "module builders (output o[8]) {\n    const CONCAT = c{4b1111, 4b0000}\n    const DUP = 3x{2b11}\n    const ARRAY = {2d2, 2d1, 2d0}\n    const FIXED = $fixed_point(3.14, 8, 4)\n    const STRUCT = <color>(.red(8d1))\n    always { o = CONCAT; }\n}\n";
    valid(source);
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
fn closing_brace_can_terminate_a_statement() {
    valid("module m (output o) { always { o = 0 } }\n");
    valid("module m () { sig a }\n");
    valid("module m (input a, output o) { always { case (a) { 0: o = 0 } } }\n");
}

#[test]
fn case_labels_support_ternary_expressions_and_single_char_assignments() {
    let source = "module m (input a, input b, output o) {\n    always {\n        case (a) {\n            0: o = 1\n            b ? 1 : 0: o = 0\n            default: o = 0\n        }\n    }\n}\n";
    let parsed = valid(source);
    assert_eq!(count(source, K::CASE_ELEM), 3);
    assert_eq!(count(source, K::ASSIGN_STAT), 3);
    assert_eq!(count(source, K::TERNARY_EXPR), 1);
    assert!(
        parsed
            .syntax_node()
            .descendants()
            .all(|node| node.kind() != K::CASE_JUNK),
        "{}",
        parsed.debug_tree()
    );
}

#[test]
fn signed_dff_across_newline_parses_as_dff_dec() {
    let source = "module m (input clk) {\n    .clk(clk) {\n        signed\n        dff counter[8]\n    }\n}\n";
    valid(source);
    assert_eq!(count(source, K::DFF_DEC), 1);
    assert_eq!(count(source, K::SIG_DEC), 0);
}

#[test]
fn duplication_and_reduction_precedence_match_grammar() {
    let source =
        "module m (input a[4]) {\n    const DUP_NEG = -2x{1}\n    const RED_CMP = |a == 1\n}\n";
    let parsed = valid(source);
    let module = parsed
        .tree()
        .items()
        .find_map(|item| match item {
            ast::Item::Module(module) => Some(module),
            ast::Item::Global(_) | ast::Item::HlsModule(_) => None,
        })
        .unwrap();
    let consts: Vec<_> = module
        .body()
        .unwrap()
        .stats()
        .filter_map(|stat| match stat {
            ast::Stat::Const(const_dec) => Some(const_dec),
            _ => None,
        })
        .collect();

    let ast::Expr::Prefix(neg) = consts[0].value().unwrap() else {
        panic!("expected prefix negate on -2x{{1}}");
    };
    assert_eq!(neg.op(), Some(ast::PrefixOp::Negate));
    assert!(matches!(neg.operand(), Some(ast::Expr::Dup(_))));

    let ast::Expr::Bin(eq) = consts[1].value().unwrap() else {
        panic!("expected equality binary expression on |a == 1");
    };
    assert_eq!(eq.op(), Some(ast::BinOp::Equal));
    let ast::Expr::Prefix(reduce) = eq.lhs().unwrap() else {
        panic!("expected reduction-or on lhs of ==");
    };
    assert_eq!(reduce.op(), Some(ast::PrefixOp::ReduceOr));
}
