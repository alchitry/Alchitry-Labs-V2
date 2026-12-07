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
