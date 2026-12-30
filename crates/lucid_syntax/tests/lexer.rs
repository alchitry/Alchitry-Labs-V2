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
fn minus_before_an_integer_or_real_remains_a_separate_operator() {
    assert_eq!(kinds("a-2"), vec![K::TYPE_ID, K::MINUS, K::INT]);
    assert_eq!(kinds("a-2.5"), vec![K::TYPE_ID, K::MINUS, K::REAL]);
    assert_eq!(kinds("1.0-0.5"), vec![K::REAL, K::MINUS, K::REAL]);
}

#[test]
fn lexes_all_punctuation_and_operators() {
    let source =
        "#( # c{ x{ ( ) [ ] { } < > . , ; : = ~ ! - + * / >> << <<< >>> & ^ | && || == != >= <= ?";
    assert_eq!(text_from_tokens(source), source);
    let non_ws: Vec<_> = kinds(source)
        .into_iter()
        .filter(|kind| *kind != K::WHITESPACE)
        .collect();
    assert_eq!(
        non_ws,
        vec![
            K::HASH_PAREN,
            K::HASH,
            K::C_OPEN,
            K::X_OPEN,
            K::L_PAREN,
            K::R_PAREN,
            K::L_BRACKET,
            K::R_BRACKET,
            K::L_BRACE,
            K::R_BRACE,
            K::LT,
            K::GT,
            K::DOT,
            K::COMMA,
            K::SEMICOLON,
            K::COLON,
            K::EQ,
            K::TILDE,
            K::BANG,
            K::MINUS,
            K::PLUS,
            K::STAR,
            K::SLASH,
            K::SHR,
            K::SHL,
            K::SHL_ARITH,
            K::SHR_ARITH,
            K::AMP,
            K::CARET,
            K::PIPE,
            K::AND_AND,
            K::OR_OR,
            K::EQ_EQ,
            K::NOT_EQ,
            K::GE,
            K::LE,
            K::QUESTION,
        ]
    );
}

#[test]
fn lexes_real_literals() {
    let source = "-1.5 .5 -.5 2. -2. 0.0 1e-5 2.5E+3 1_000.25";
    assert_eq!(text_from_tokens(source), source);
    let non_ws: Vec<_> = kinds(source)
        .into_iter()
        .filter(|kind| *kind != K::WHITESPACE)
        .collect();
    assert_eq!(
        non_ws,
        vec![
            K::MINUS,
            K::REAL,
            K::REAL,
            K::MINUS,
            K::REAL,
            K::REAL,
            K::MINUS,
            K::REAL,
            K::REAL,
            K::REAL,
            K::REAL,
            K::REAL,
        ]
    );
}

#[test]
fn lexes_string_literals_and_escapes() {
    let source = r#""hello" "a\"b\\c" """#;
    assert_eq!(text_from_tokens(source), source);
    assert_eq!(
        kinds(source),
        vec![
            K::STRING,
            K::WHITESPACE,
            K::STRING,
            K::WHITESPACE,
            K::STRING,
        ]
    );
}

#[test]
fn lexes_line_and_block_comments() {
    let source = "// line note\n/* block\ncomment */";
    assert_eq!(text_from_tokens(source), source);
    assert_eq!(
        kinds(source),
        vec![K::COMMENT, K::NEWLINE, K::BLOCK_COMMENT]
    );
}

#[test]
fn lexes_lf_and_crlf_newlines() {
    let source = "a\nb\r\nc";
    assert_eq!(text_from_tokens(source), source);
    assert_eq!(
        kinds(source),
        vec![K::TYPE_ID, K::NEWLINE, K::TYPE_ID, K::NEWLINE, K::TYPE_ID,]
    );
}

#[test]
fn unterminated_block_comment_and_string_literal_are_lossless() {
    let unclosed_comment = "/* unclosed";
    assert_eq!(text_from_tokens(unclosed_comment), unclosed_comment);
    assert_eq!(
        kinds(unclosed_comment),
        vec![K::SLASH, K::STAR, K::WHITESPACE, K::TYPE_ID]
    );

    let unclosed_string = "\"unclosed\nnext";
    assert_eq!(text_from_tokens(unclosed_string), unclosed_string);
    assert_eq!(
        kinds(unclosed_string),
        vec![K::ERROR_TOKEN, K::TYPE_ID, K::NEWLINE, K::TYPE_ID]
    );
}

#[test]
fn function_ids_require_lowercase_start() {
    let source = "$clog2 $fixed_point $ $UPPER";
    assert_eq!(text_from_tokens(source), source);
    assert_eq!(
        kinds(source),
        vec![
            K::FUNCTION_ID,
            K::WHITESPACE,
            K::FUNCTION_ID,
            K::WHITESPACE,
            K::ERROR_TOKEN,
            K::WHITESPACE,
            K::ERROR_TOKEN,
            K::CONST_ID,
        ]
    );
}

#[test]
fn radix_literals_handle_xz_underscores_leading_zero_widths_and_bare_markers() {
    let source = "8hF_xZ 4b1_0xz 16d1_000 0b10 0d5 h b d";
    assert_eq!(text_from_tokens(source), source);
    assert_eq!(
        kinds(source),
        vec![
            K::HEX,
            K::WHITESPACE,
            K::BIN,
            K::WHITESPACE,
            K::DEC,
            K::WHITESPACE,
            K::INT,
            K::BIN,
            K::WHITESPACE,
            K::INT,
            K::DEC,
            K::WHITESPACE,
            K::TYPE_ID,
            K::WHITESPACE,
            K::TYPE_ID,
            K::WHITESPACE,
            K::TYPE_ID,
        ]
    );
}

#[test]
fn unknown_characters_become_error_tokens_without_losing_utf8() {
    let source = "@λ";
    assert_eq!(kinds(source), vec![K::ERROR_TOKEN, K::ERROR_TOKEN]);
    assert_eq!(text_from_tokens(source), source);
}

#[test]
fn block_comments_preserve_offsets_with_internal_slashes_strings_utf8_and_slash_star_slash() {
    let url_comment = "/* http://example.com */ sig a\n/* é */";
    assert_eq!(text_from_tokens(url_comment), url_comment);
    assert!(lucid_syntax::parse(url_comment).syntax_node().text() == url_comment);

    let quoted_close = "/* \"*/\" */ sig a";
    assert_eq!(text_from_tokens(quoted_close), quoted_close);
    assert!(lucid_syntax::parse(quoted_close).syntax_node().text() == quoted_close);

    assert_eq!(kinds("/*/"), vec![K::SLASH, K::STAR, K::SLASH]);
    assert_eq!(kinds("/*/*/"), vec![K::BLOCK_COMMENT]);
}

#[test]
fn signed_radix_literals_lex_cleanly_without_breaking_identifiers() {
    let source = "sd8 4sb0010 8shFF sb1011 shF sbx sbz 8shx 4sb10x{ shift sdata sb sh sd sb_ sh_ sd_ b_ h_ d_ 0sb10 12s";
    assert_eq!(text_from_tokens(source), source);
    let non_ws: Vec<_> = kinds(source)
        .into_iter()
        .filter(|kind| *kind != K::WHITESPACE)
        .collect();
    assert_eq!(
        non_ws,
        vec![
            K::DEC,     // sd8
            K::BIN,     // 4sb0010
            K::HEX,     // 8shFF
            K::BIN,     // sb1011
            K::HEX,     // shF
            K::BIN,     // sbx
            K::BIN,     // sbz
            K::HEX,     // 8shx
            K::BIN,     // 4sb10
            K::X_OPEN,  // x{
            K::TYPE_ID, // shift
            K::TYPE_ID, // sdata
            K::TYPE_ID, // sb
            K::TYPE_ID, // sh
            K::TYPE_ID, // sd
            K::TYPE_ID, // sb_
            K::TYPE_ID, // sh_
            K::TYPE_ID, // sd_
            K::TYPE_ID, // b_
            K::TYPE_ID, // h_
            K::TYPE_ID, // d_
            K::INT,     // 0
            K::BIN,     // sb10
            K::INT,     // 12
            K::TYPE_ID, // s
        ]
    );
}
