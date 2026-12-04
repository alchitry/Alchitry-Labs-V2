use lucid_syntax::{SyntaxKind as K, T, lex};

fn kinds(text: &str) -> Vec<K> {
    lex(text).into_iter().map(|token| token.kind).collect()
}

fn text_from_tokens(text: &str) -> String {
    let mut offset = 0usize;
    let mut output = String::new();
    for token in lex(text) {
        let len = u32::from(token.len) as usize;
        output.push_str(&text[offset..offset + len]);
        offset += len;
    }
    assert_eq!(offset, text.len());
    output
}

#[test]
fn keywords_win_ties_and_remain_reserved() {
    assert_eq!(
        kinds(
            "global module testbench input output inout signed sig dff const enum struct fun test always if else case default repeat"
        ),
        vec![
            K::GLOBAL_KW,
            K::WHITESPACE,
            K::MODULE_KW,
            K::WHITESPACE,
            K::TESTBENCH_KW,
            K::WHITESPACE,
            K::INPUT_KW,
            K::WHITESPACE,
            K::OUTPUT_KW,
            K::WHITESPACE,
            K::INOUT_KW,
            K::WHITESPACE,
            K::SIGNED_KW,
            K::WHITESPACE,
            K::SIG_KW,
            K::WHITESPACE,
            K::DFF_KW,
            K::WHITESPACE,
            K::CONST_KW,
            K::WHITESPACE,
            K::ENUM_KW,
            K::WHITESPACE,
            K::STRUCT_KW,
            K::WHITESPACE,
            K::FUN_KW,
            K::WHITESPACE,
            K::TEST_KW,
            K::WHITESPACE,
            K::ALWAYS_KW,
            K::WHITESPACE,
            K::IF_KW,
            K::WHITESPACE,
            K::ELSE_KW,
            K::WHITESPACE,
            K::CASE_KW,
            K::WHITESPACE,
            K::DEFAULT_KW,
            K::WHITESPACE,
            K::REPEAT_KW,
        ]
    );
    assert_eq!(
        kinds("moduleA ifx testbench2"),
        vec![
            K::TYPE_ID,
            K::WHITESPACE,
            K::TYPE_ID,
            K::WHITESPACE,
            K::TYPE_ID
        ]
    );
    assert_eq!(T![module], K::MODULE_KW);
    assert_eq!(T![x_open], K::X_OPEN);
    assert_eq!(T![;], K::SEMICOLON);
}

#[test]
fn number_and_identifier_ties_follow_grammar_priority() {
    assert_eq!(
        kinds("hab head hello b01 bad d12 HFF 8hFF 0hFF _ 12abc 1hFFhello"),
        vec![
            K::HEX,
            K::WHITESPACE,
            K::HEX,
            K::WHITESPACE,
            K::TYPE_ID,
            K::WHITESPACE,
            K::BIN,
            K::WHITESPACE,
            K::TYPE_ID,
            K::WHITESPACE,
            K::DEC,
            K::WHITESPACE,
            K::CONST_ID,
            K::WHITESPACE,
            K::HEX,
            K::WHITESPACE,
            K::INT,
            K::HEX,
            K::WHITESPACE,
            K::INT,
            K::WHITESPACE,
            K::INT,
            K::TYPE_ID,
            K::WHITESPACE,
            K::HEX,
            K::TYPE_ID,
        ]
    );
    assert_eq!(
        kinds("FOO Foo"),
        vec![K::CONST_ID, K::WHITESPACE, K::SPACE_ID]
    );
    assert_eq!(
        kinds("10d402 -10d402"),
        vec![K::DEC, K::WHITESPACE, K::MINUS, K::DEC]
    );
}

#[test]
fn x_brace_predicate_splits_inside_words_and_numbers() {
    assert_eq!(
        kinds("ax{ fooxx{ 8hFFx{ ifx{ x{"),
        vec![
            K::TYPE_ID,
            K::X_OPEN,
            K::WHITESPACE,
            K::TYPE_ID,
            K::X_OPEN,
            K::WHITESPACE,
            K::HEX,
            K::X_OPEN,
            K::WHITESPACE,
            K::IF_KW,
            K::X_OPEN,
            K::WHITESPACE,
            K::X_OPEN,
        ]
    );
}

#[test]
fn minus_before_an_integer_remains_a_separate_operator() {
    assert_eq!(kinds("a-2"), vec![K::TYPE_ID, K::MINUS, K::INT]);
    assert_eq!(kinds("a-2.5"), vec![K::TYPE_ID, K::REAL]);
}

#[test]
fn punctuation_real_strings_comments_and_newlines_are_lossless() {
    let source = "#( # c{ x{ ( ) [ ] { } < > . , ; : = ~ ! - + * / >> << <<< >>> & ^ | && || == != >= <= ?\n-1.5 2. STRING\\\"x\" // note\r\n/* block */";
    assert_eq!(text_from_tokens(source), source);
    let actual = kinds(source);
    assert!(actual.contains(&K::HASH_PAREN));
    assert!(actual.contains(&K::C_OPEN));
    assert!(actual.contains(&K::REAL));
    assert!(actual.contains(&K::STRING));
    assert!(actual.contains(&K::COMMENT));
    assert!(actual.contains(&K::BLOCK_COMMENT), "{:?}", lex(source));
    assert_eq!(actual.iter().filter(|kind| **kind == K::NEWLINE).count(), 2);
    assert!(actual.contains(&K::SHL_ARITH));
    assert!(actual.contains(&K::SHR_ARITH));
}

#[test]
fn unknown_characters_become_error_tokens_without_losing_utf8() {
    let source = "@λ";
    assert_eq!(kinds(source), vec![K::ERROR_TOKEN, K::ERROR_TOKEN]);
    assert_eq!(text_from_tokens(source), source);
}
