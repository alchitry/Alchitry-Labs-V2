use crate::{
    SyntaxKind,
    parser::{Parser, TokenSet},
};

use super::expr::expr as parse_expr;

const NAME_RECOVERY: TokenSet = TokenSet::new(&[
    SyntaxKind::NEWLINE,
    SyntaxKind::COMMA,
    SyntaxKind::COLON,
    SyntaxKind::EQ,
    SyntaxKind::SEMICOLON,
    SyntaxKind::R_PAREN,
    SyntaxKind::R_BRACKET,
    SyntaxKind::R_BRACE,
    SyntaxKind::L_BRACE,
    SyntaxKind::TYPE_ID,
    SyntaxKind::CONST_ID,
    SyntaxKind::SPACE_ID,
]);

pub fn name(parser: &mut Parser<'_>) {
    let marker = parser.start();
    match parser.nth(0) {
        Some(SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID) => {
            parser.bump();
        }
        _ => {
            if parser.at_eof() || parser.at_ts(NAME_RECOVERY) {
                parser.expect(SyntaxKind::TYPE_ID);
            } else {
                parser.err_recover("expected name", NAME_RECOVERY);
            }
        }
    }
    marker.complete(parser, SyntaxKind::NAME);
}

pub fn signal_width(parser: &mut Parser<'_>) {
    let marker = parser.start();
    while parser.at(SyntaxKind::L_BRACKET) {
        array_size(parser);
    }
    if parser.at(SyntaxKind::LT) {
        struct_type(parser);
    }
    marker.complete(parser, SyntaxKind::SIGNAL_WIDTH);
}

pub fn array_size(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::L_BRACKET);
    parser.eat_nls();
    parse_expr(parser);
    parser.eat_nls_before(SyntaxKind::R_BRACKET);
    parser.expect_close(SyntaxKind::R_BRACKET, TokenSet::default());
    marker.complete(parser, SyntaxKind::ARRAY_SIZE);
}

pub fn struct_type(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::LT);
    parser.eat_nls();
    name(parser);
    parser.eat_nls();
    if parser.eat(SyntaxKind::DOT) {
        parser.eat_nls();
        name(parser);
        parser.eat_nls();
    }
    parser.expect(SyntaxKind::GT);
    marker.complete(parser, SyntaxKind::STRUCT_TYPE);
}

/// Returns `true` when the upcoming tokens look like `fixed<INT, FRAC>` (with a
/// comma separating the integer and fractional width expressions inside `<...>`),
/// distinguishing it from a struct member literally named `fixed` with a struct
/// type like `fixed<MyStruct>`.
pub(crate) fn fixed_type_follows(parser: &Parser<'_>) -> bool {
    if !parser.at_contextual_kw("fixed") || parser.nth_skip_nls(1) != Some(SyntaxKind::LT) {
        return false;
    }
    let mut seen_lt = false;
    let mut angle_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut has_top_comma = false;
    for kind in parser.lookahead().skip(1) {
        if !seen_lt {
            if kind == SyntaxKind::NEWLINE {
                continue;
            }
            if kind != SyntaxKind::LT {
                return false;
            }
            seen_lt = true;
            angle_depth = 1;
            continue;
        }
        match kind {
            SyntaxKind::L_PAREN | SyntaxKind::L_BRACKET => paren_depth += 1,
            SyntaxKind::R_PAREN | SyntaxKind::R_BRACKET => {
                paren_depth = paren_depth.saturating_sub(1);
            }
            SyntaxKind::LT if paren_depth == 0 => angle_depth += 1,
            SyntaxKind::GT if paren_depth == 0 => {
                angle_depth -= 1;
                if angle_depth == 0 {
                    return has_top_comma;
                }
            }
            SyntaxKind::COMMA if paren_depth == 0 && angle_depth == 1 => {
                has_top_comma = true;
            }
            SyntaxKind::SEMICOLON | SyntaxKind::L_BRACE | SyntaxKind::R_BRACE => return false,
            _ => {}
        }
    }
    false
}

pub(crate) fn fixed_type(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect_contextual_kw("fixed", SyntaxKind::FIXED_KW);
    parser.eat_nls();
    parser.expect(SyntaxKind::LT);
    parser.eat_nls();
    super::expr::expr_no_compare(parser);
    parser.eat_nls();
    parser.expect(SyntaxKind::COMMA);
    parser.eat_nls();
    super::expr::expr_no_compare(parser);
    parser.eat_nls_before(SyntaxKind::GT);
    parser.expect(SyntaxKind::GT);
    marker.complete(parser, SyntaxKind::FIXED_TYPE);
}
