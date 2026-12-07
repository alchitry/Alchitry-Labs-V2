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
