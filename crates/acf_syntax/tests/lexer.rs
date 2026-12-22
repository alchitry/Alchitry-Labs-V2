use acf_syntax::{SyntaxKind as K, lex};

fn kinds(text: &str) -> Vec<K> {
    lex(text).into_iter().map(|token| token.kind).collect()
}

#[test]
fn frequency_units_win_name_ties() {
    assert_eq!(
        kinds("Hz MHz kHz GHz hz"),
        vec![
            K::FREQ_UNIT,
            K::WHITESPACE,
            K::FREQ_UNIT,
            K::WHITESPACE,
            K::FREQ_UNIT,
            K::WHITESPACE,
            K::FREQ_UNIT,
            K::WHITESPACE,
            K::FREQ_UNIT,
        ]
    );
    assert_eq!(kinds("MHzSignal"), vec![K::BASIC_NAME]);
}

#[test]
fn native_block_is_one_token_and_leaves_its_closing_brace() {
    let text = "native { set x {y};\n } pin";
    let tokens = lex(text);
    assert_eq!(tokens[0].kind, K::NATIVE_BLOCK);
    assert_eq!(tokens[1].kind, K::R_BRACE);
    assert_eq!(tokens[2].kind, K::WHITESPACE);
    assert_eq!(tokens[3].kind, K::PIN_KW);
    let rebuilt: String = tokens
        .iter()
        .scan(0usize, |offset, token| {
            let end = *offset + u32::from(token.len) as usize;
            let part = text[*offset..end].to_owned();
            *offset = end;
            Some(part)
        })
        .collect();
    assert_eq!(rebuilt, text);
}

#[test]
fn number_and_newline_tokens_match_acf_forms() {
    assert_eq!(
        kinds("1 1.  .5 100MHz\r\n"),
        vec![
            K::INT,
            K::WHITESPACE,
            K::REAL,
            K::WHITESPACE,
            K::REAL,
            K::WHITESPACE,
            K::INT,
            K::FREQ_UNIT,
            K::NEWLINE,
        ]
    );
}

#[test]
fn metadata_block_comments_are_trivia() {
    assert_eq!(
        kinds("/**\n \"name\" : \"board\"\n**/"),
        vec![K::BLOCK_COMMENT]
    );
}

#[test]
fn unterminated_block_comment_emits_error_token_and_continues() {
    let text = "/* foo";
    assert_eq!(
        kinds(text),
        vec![K::ERROR_TOKEN, K::WHITESPACE, K::BASIC_NAME]
    );
    let total_len: usize = lex(text)
        .iter()
        .map(|token| u32::from(token.len) as usize)
        .sum();
    assert_eq!(total_len, text.len());
}

#[test]
fn unterminated_native_block_consumes_until_eof_without_r_brace() {
    let text = "native { a { b }";
    let tokens = lex(text);
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].kind, K::NATIVE_BLOCK);
    assert_eq!(u32::from(tokens[0].len) as usize, text.len());
}

#[test]
fn native_before_whitespace_and_brace_starts_block_while_pin_native_is_basic_name() {
    assert_eq!(
        kinds("native \n\t { body }"),
        vec![K::NATIVE_BLOCK, K::R_BRACE]
    );
    assert_eq!(
        kinds("pin native A1"),
        vec![
            K::PIN_KW,
            K::WHITESPACE,
            K::BASIC_NAME,
            K::WHITESPACE,
            K::BASIC_NAME,
        ]
    );
}

#[test]
fn line_comments_standalone_cr_utf8_errors_and_pin_keyword_boundaries() {
    assert_eq!(
        kinds("// hello\rpin pin1 @λ"),
        vec![
            K::COMMENT,
            K::NEWLINE,
            K::PIN_KW,
            K::WHITESPACE,
            K::BASIC_NAME,
            K::WHITESPACE,
            K::ERROR_TOKEN,
            K::ERROR_TOKEN,
        ]
    );
    let text = "// hello\rpin pin1 @λ";
    let rebuilt: String = lex(text)
        .iter()
        .scan(0usize, |offset, token| {
            let end = *offset + u32::from(token.len) as usize;
            let part = text[*offset..end].to_owned();
            *offset = end;
            Some(part)
        })
        .collect();
    assert_eq!(rebuilt, text);
}
