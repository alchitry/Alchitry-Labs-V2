use std::{fs, path::Path};

use lucid_syntax::{SyntaxKind, parse};

#[test]
fn missing_ternary_question_keeps_following_code_parseable() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("test_data/parser/err/missing_ternary_question.luc");
    let text = fs::read_to_string(path).unwrap();
    let parsed = parse(&text);

    assert_eq!(parsed.errors().len(), 1, "{}", parsed.debug_tree());
    assert_eq!(
        u32::from(parsed.errors()[0].range.start()) as usize,
        text.find("1 : 16").unwrap(),
        "{}",
        parsed.debug_tree()
    );

    let root = parsed.syntax_node();
    assert_eq!(
        root.descendants()
            .filter(|node| node.kind() == SyntaxKind::MODULE_INST)
            .count(),
        6,
        "{}",
        parsed.debug_tree()
    );
    assert_eq!(
        root.descendants()
            .filter(|node| node.kind() == SyntaxKind::ASSIGN_STAT)
            .count(),
        10,
        "{}",
        parsed.debug_tree()
    );
}

#[test]
fn unexpected_always_token_recovers_at_the_next_line() {
    let text = "module m () {\n    always {\n        @\n        out = 1\n    }\n}\n";
    let parsed = parse(text);

    assert_eq!(parsed.errors().len(), 1, "{}", parsed.debug_tree());
    assert_eq!(
        parsed
            .syntax_node()
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::ASSIGN_STAT)
            .count(),
        1,
        "{}",
        parsed.debug_tree()
    );
}

#[test]
fn unclosed_connection_paren_does_not_consume_following_lines() {
    let text = "module m () {\n    child a (#P(value\n    child b (#P(1))\n    always {\n        out = 1\n    }\n}\n";
    let parsed = parse(text);
    let root = parsed.syntax_node();

    assert_eq!(parsed.errors().len(), 1, "{}", parsed.debug_tree());
    assert_eq!(
        root.descendants()
            .filter(|node| node.kind() == SyntaxKind::MODULE_INST)
            .count(),
        2,
        "{}",
        parsed.debug_tree()
    );
    assert_eq!(
        root.descendants()
            .filter(|node| node.kind() == SyntaxKind::ASSIGN_STAT)
            .count(),
        1,
        "{}",
        parsed.debug_tree()
    );
}

#[test]
fn recovers_inside_case_if_and_repeat_blocks() {
    let text = "module m (input a, output o) {\n\
                always {\n\
                    case (a) {\n\
                        0: @\n\
                        1: o = 1\n\
                    }\n\
                    if (a) {\n\
                        @\n\
                        o = 0\n\
                    }\n\
                    repeat(i, 4) {\n\
                        @\n\
                        o = i\n\
                    }\n\
                }\n\
                }\n";
    let parsed = parse(text);
    assert_eq!(parsed.syntax_node().text().to_string(), text);
    assert!(!parsed.errors().is_empty());
    assert_eq!(
        parsed
            .syntax_node()
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::ASSIGN_STAT)
            .count(),
        3,
        "{}",
        parsed.debug_tree()
    );
}

#[test]
fn recovers_inside_assign_block_and_inst_cons() {
    let text = "module m (input clk) {\n\
                .clk(clk) {\n\
                    @\n\
                    dff q\n\
                }\n\
                child u (@, .clk(clk))\n\
                }\n";
    let parsed = parse(text);
    assert_eq!(parsed.syntax_node().text().to_string(), text);
    assert!(!parsed.errors().is_empty());
    assert_eq!(
        parsed
            .syntax_node()
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::DFF_DEC)
            .count(),
        1,
        "{}",
        parsed.debug_tree()
    );
    assert_eq!(
        parsed
            .syntax_node()
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::MODULE_INST)
            .count(),
        1,
        "{}",
        parsed.debug_tree()
    );
}

#[test]
fn reports_two_statements_on_one_line_without_semicolon() {
    let text = "module m () {\n    sig a = 1 sig b = 2\n}\n";
    let parsed = parse(text);
    assert_eq!(parsed.syntax_node().text().to_string(), text);
    assert!(
        parsed
            .errors()
            .iter()
            .any(|error| error.message.contains("expected newline or ';'")),
        "{:?}",
        parsed.errors()
    );
}

#[test]
fn reports_test_and_fun_without_body_and_recovers_to_next_declaration() {
    let text = "module m () {\n    test run\n    sig a\n    fun helper\n    sig b\n}\n";
    let parsed = parse(text);
    assert_eq!(parsed.syntax_node().text().to_string(), text);
    assert!(
        parsed
            .errors()
            .iter()
            .any(|error| error.message.contains("test blocks are not supported")),
        "{:?}",
        parsed.errors()
    );
    assert!(
        parsed
            .errors()
            .iter()
            .any(|error| error.message.contains("fun blocks are not supported")),
        "{:?}",
        parsed.errors()
    );
    assert_eq!(
        parsed
            .syntax_node()
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::SIG_DEC)
            .count(),
        2,
        "{}",
        parsed.debug_tree()
    );
}

#[test]
fn recovers_at_top_level_global_param_list_and_port_list() {
    let text = "garbage_top\n\
                global G {\n\
                    bad_item\n\
                    const OK = 1\n\
                }\n\
                module m #(P = 1 (input a, bad_dir b, output c) {\n\
                    sig x\n\
                }\n";
    let parsed = parse(text);
    assert_eq!(parsed.syntax_node().text().to_string(), text);
    assert!(!parsed.errors().is_empty());
    assert_eq!(
        parsed
            .syntax_node()
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::CONST_DEC)
            .count(),
        1,
        "{}",
        parsed.debug_tree()
    );
    assert_eq!(
        parsed
            .syntax_node()
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::SIG_DEC)
            .count(),
        1,
        "{}",
        parsed.debug_tree()
    );
}

#[test]
fn unclosed_delimiters_never_panic_and_preserve_source() {
    for input in [
        "module m () { sig a = (1 + 2\n",
        "module m () { sig a = x[1 + 2\n",
        "module m () { sig a = {1, 2\n",
        "module m () { always { if (a { o = 1\n",
    ] {
        let parsed = parse(input);
        assert!(!parsed.errors().is_empty(), "expected error for {input:?}");
        assert_eq!(parsed.syntax_node().text().to_string(), input);
    }
}
