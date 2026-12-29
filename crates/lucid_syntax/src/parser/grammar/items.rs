use rowan::TextRange;

use crate::{
    SyntaxKind,
    parser::{Parser, TokenSet},
};

use super::{expr::expr as parse_expr, hls, stats, stats::module_body, types};

pub(crate) const ITEM_RECOVERY: TokenSet = TokenSet::new(&[
    SyntaxKind::GLOBAL_KW,
    SyntaxKind::MODULE_KW,
    SyntaxKind::TESTBENCH_KW,
    SyntaxKind::HASH_BRACKET,
]);
const DECLARATION_START: TokenSet = TokenSet::new(&[
    SyntaxKind::CONST_KW,
    SyntaxKind::ENUM_KW,
    SyntaxKind::STRUCT_KW,
]);

pub fn source(parser: &mut Parser<'_>) {
    let marker = parser.start();
    while let Some(kind) = parser.nth(0) {
        let before = parser.position();
        match kind {
            SyntaxKind::GLOBAL_KW => global(parser),
            SyntaxKind::MODULE_KW => module(parser),
            SyntaxKind::HASH_BRACKET => match peek_after_attributes_token(parser) {
                Some((SyntaxKind::TYPE_ID, "hls")) => hls::hls_module(parser),
                _ => module(parser),
            },
            SyntaxKind::TESTBENCH_KW => unsupported_testbench(parser),
            SyntaxKind::TYPE_ID if parser.at_contextual_kw("hls") => hls::hls_module(parser),
            SyntaxKind::NEWLINE => {
                parser.bump();
            }
            _ => parser.err_recover(
                "Unexpected token at top level. Expected 'module', 'global', 'hls module', or 'hls pipeline'.",
                ITEM_RECOVERY,
            ),
        }
        parser.assert_progress(before);
    }
    marker.complete(parser, SyntaxKind::SOURCE_FILE);
}

pub(crate) fn attributes(parser: &mut Parser<'_>) {
    while parser.at(SyntaxKind::HASH_BRACKET) {
        let before = parser.position();
        attribute(parser);
        parser.eat_nls();
        parser.assert_progress(before);
    }
}

pub(crate) fn attribute(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::HASH_BRACKET);
    parser.eat_nls();
    types::name(parser);
    parser.eat_nls();
    if parser.eat(SyntaxKind::L_PAREN) {
        if parens_contain_arrow(parser) {
            let mut paren_depth = 1usize;
            let mut bracket_depth = 0usize;
            while !parser.at_eof() {
                match parser.nth(0) {
                    Some(SyntaxKind::L_PAREN) => {
                        paren_depth += 1;
                        parser.bump();
                    }
                    Some(SyntaxKind::R_PAREN) => {
                        paren_depth -= 1;
                        parser.bump();
                        if paren_depth == 0 {
                            break;
                        }
                    }
                    Some(SyntaxKind::L_BRACKET) => {
                        bracket_depth += 1;
                        parser.bump();
                    }
                    Some(SyntaxKind::R_BRACKET) => {
                        if bracket_depth == 0 {
                            // Missing closing ')' before ']'
                            parser.error("expected ')'", parser.current_range());
                            break;
                        }
                        bracket_depth -= 1;
                        parser.bump();
                    }
                    Some(SyntaxKind::L_BRACE | SyntaxKind::R_BRACE) => {
                        parser.error("expected ')'", parser.current_range());
                        break;
                    }
                    Some(_) => {
                        parser.bump();
                    }
                    None => break,
                }
            }
        } else {
            parser.eat_nls();
            while !parser.at_eof() && !parser.at(SyntaxKind::R_PAREN) {
                let before = parser.position();
                hls::attr_arg(parser);
                if parser.at_skip_nls(SyntaxKind::R_PAREN) {
                    parser.eat_nls();
                    break;
                }
                if !parser.at_skip_nls(SyntaxKind::COMMA) {
                    break;
                }
                parser.eat_nls();
                parser.eat(SyntaxKind::COMMA);
                parser.eat_nls();
                if parser.at(SyntaxKind::R_PAREN) || parser.position() == before {
                    break;
                }
            }
            parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::R_BRACKET]));
        }
        parser.eat_nls();
    }
    parser.expect_close(
        SyntaxKind::R_BRACKET,
        TokenSet::new(&[
            SyntaxKind::NEWLINE,
            SyntaxKind::MODULE_KW,
            SyntaxKind::DFF_KW,
            SyntaxKind::SIGNED_KW,
        ]),
    );
    marker.complete(parser, SyntaxKind::ATTRIBUTE);
}

fn parens_contain_arrow(parser: &Parser<'_>) -> bool {
    let mut paren_depth = 1usize;
    let mut bracket_depth = 0usize;
    for kind in parser.lookahead() {
        match kind {
            SyntaxKind::ARROW => return true,
            SyntaxKind::L_PAREN => paren_depth += 1,
            SyntaxKind::R_PAREN => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    return false;
                }
            }
            SyntaxKind::L_BRACKET => bracket_depth += 1,
            SyntaxKind::R_BRACKET => {
                if bracket_depth == 0 {
                    return false;
                }
                bracket_depth -= 1;
            }
            SyntaxKind::L_BRACE | SyntaxKind::R_BRACE => return false,
            _ => {}
        }
    }
    false
}

/// Peeks past any leading `#[...]` attributes and newlines to return the next token kind.
pub(crate) fn peek_after_attributes(parser: &Parser<'_>) -> Option<SyntaxKind> {
    peek_after_attributes_token(parser).map(|(kind, _)| kind)
}

fn peek_after_attributes_token<'a>(parser: &Parser<'a>) -> Option<(SyntaxKind, &'a str)> {
    let mut iter = parser.lookahead_tokens().peekable();
    loop {
        while matches!(iter.peek(), Some((SyntaxKind::NEWLINE, _))) {
            iter.next();
        }
        if !matches!(iter.peek(), Some((SyntaxKind::HASH_BRACKET, _))) {
            return iter.next();
        }
        iter.next(); // consume HASH_BRACKET
        let mut depth = 1usize;
        for (kind, _) in iter.by_ref() {
            match kind {
                SyntaxKind::L_BRACKET | SyntaxKind::HASH_BRACKET => depth += 1,
                SyntaxKind::R_BRACKET => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                SyntaxKind::L_BRACE | SyntaxKind::R_BRACE => break,
                _ => {}
            }
        }
    }
}

pub fn global(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::GLOBAL_KW);
    parser.eat_nls();
    types::name(parser);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_BRACE);
    while !parser.at_eof() && !parser.at(SyntaxKind::R_BRACE) && !parser.at_ts(ITEM_RECOVERY) {
        let before = parser.position();
        if parser.eat(SyntaxKind::NEWLINE) {
            parser.assert_progress(before);
            continue;
        }
        if parser.at_ts(DECLARATION_START) {
            global_stat(parser);
        } else {
            parser.err_recover(
                "Unexpected token inside 'global' block. Expected 'const', 'enum', or 'struct'.",
                DECLARATION_START.union(TokenSet::new(&[
                    SyntaxKind::R_BRACE,
                    SyntaxKind::NEWLINE,
                    SyntaxKind::MODULE_KW,
                    SyntaxKind::GLOBAL_KW,
                ])),
            );
        }
        parser.assert_progress(before);
    }
    parser.expect(SyntaxKind::R_BRACE);
    marker.complete(parser, SyntaxKind::GLOBAL);
}

fn global_stat(parser: &mut Parser<'_>) {
    match parser.nth(0) {
        Some(SyntaxKind::CONST_KW) => stats::const_dec(parser),
        Some(SyntaxKind::ENUM_KW) => stats::enum_dec(parser),
        Some(SyntaxKind::STRUCT_KW) => stats::struct_dec(parser),
        _ => {}
    }
}

pub fn module(parser: &mut Parser<'_>) {
    let marker = parser.start();
    attributes(parser);
    parser.expect(SyntaxKind::MODULE_KW);
    parser.eat_nls();
    types::name(parser);
    parser.eat_nls();
    if parser.at(SyntaxKind::HASH_PAREN) {
        param_list(parser);
        parser.eat_nls();
    }
    port_list(parser);
    parser.eat_nls();
    module_body(parser);
    marker.complete(parser, SyntaxKind::MODULE);
}

pub(crate) fn param_list(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::HASH_PAREN);
    parser.eat_nls();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_PAREN) && !parser.at_ts(ITEM_RECOVERY) {
        let before = parser.position();
        param_dec(parser);
        parser.eat_nls();
        if !parser.eat(SyntaxKind::COMMA) {
            break;
        }
        parser.eat_nls();
        if parser.position() == before || parser.at(SyntaxKind::R_PAREN) {
            break;
        }
    }
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::L_BRACE]));
    marker.complete(parser, SyntaxKind::PARAM_LIST);
}

fn param_dec(parser: &mut Parser<'_>) {
    let marker = parser.start();
    types::name(parser);
    parser.eat_nls();
    if matches!(parser.nth(0), Some(SyntaxKind::EQ | SyntaxKind::TILDE)) {
        param_default(parser);
    }
    parser.eat_nls();
    if parser.eat(SyntaxKind::COLON) {
        parser.eat_nls();
        param_constraint(parser);
    }
    marker.complete(parser, SyntaxKind::PARAM_DEC);
}

fn param_default(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.bump();
    parser.eat_nls();
    parse_expr(parser);
    marker.complete(parser, SyntaxKind::PARAM_DEFAULT);
}

fn param_constraint(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parse_expr(parser);
    marker.complete(parser, SyntaxKind::PARAM_CONSTRAINT);
}

fn port_list(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_PAREN) && !parser.at_ts(ITEM_RECOVERY) {
        let before = parser.position();
        port_dec(parser);
        parser.eat_nls();
        if !parser.eat(SyntaxKind::COMMA) {
            break;
        }
        parser.eat_nls();
        if parser.position() == before || parser.at(SyntaxKind::R_PAREN) {
            break;
        }
    }
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::L_BRACE]));
    marker.complete(parser, SyntaxKind::PORT_LIST);
}

fn port_dec(parser: &mut Parser<'_>) {
    let marker = parser.start();
    if parser.eat(SyntaxKind::SIGNED_KW) {
        parser.eat_nls();
    }
    port_direction(parser);
    parser.eat_nls();
    types::name(parser);
    types::signal_width(parser);
    marker.complete(parser, SyntaxKind::PORT_DEC);
}

fn port_direction(parser: &mut Parser<'_>) {
    let marker = parser.start();
    match parser.nth(0) {
        Some(SyntaxKind::INPUT_KW | SyntaxKind::OUTPUT_KW | SyntaxKind::INOUT_KW) => {
            parser.bump();
        }
        _ => {
            parser.expect(SyntaxKind::INPUT_KW);
        }
    }
    marker.complete(parser, SyntaxKind::PORT_DIRECTION);
}

pub(crate) fn skip_balanced_braces(parser: &mut Parser<'_>) -> bool {
    if !parser.at(SyntaxKind::L_BRACE) {
        return false;
    }
    let mut depth = 0usize;
    while let Some(kind) = parser.nth(0) {
        match kind {
            SyntaxKind::L_BRACE | SyntaxKind::C_OPEN | SyntaxKind::X_OPEN => depth += 1,
            SyntaxKind::R_BRACE => {
                depth -= 1;
                parser.bump();
                if depth == 0 {
                    return true;
                }
                continue;
            }
            _ => {}
        }
        parser.bump();
    }
    false
}

fn unsupported_testbench(parser: &mut Parser<'_>) {
    let marker = parser.start();
    let start = parser.current_offset();
    parser.bump();

    while !parser.at_eof() && !parser.at(SyntaxKind::L_BRACE) {
        if parser.at_ts(ITEM_RECOVERY) {
            break;
        }
        parser.bump();
    }
    if parser.at(SyntaxKind::L_BRACE) {
        skip_balanced_braces(parser);
    }

    let end = parser.last_end().unwrap_or(start);
    parser.error_range(
        "testbenches are not supported; use a Python testbench",
        TextRange::new(start, end.max(start)),
    );
    marker.complete(parser, SyntaxKind::ERROR);
}
