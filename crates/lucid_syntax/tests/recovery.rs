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
