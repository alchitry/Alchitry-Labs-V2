use rowan::TextRange;

use crate::{
    SyntaxKind,
    parser::{Parser, TokenSet},
};

use super::{expr::expr as parse_expr, stats::module_body, types};

const ITEM_RECOVERY: TokenSet = TokenSet::new(&[
    SyntaxKind::GLOBAL_KW,
    SyntaxKind::MODULE_KW,
    SyntaxKind::TESTBENCH_KW,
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
            SyntaxKind::TESTBENCH_KW => unsupported_testbench(parser),
            SyntaxKind::NEWLINE => {
                parser.bump();
            }
            _ => parser.err_recover("unexpected token at top level", ITEM_RECOVERY),
        }
        parser.assert_progress(before);
    }
    marker.complete(parser, SyntaxKind::SOURCE_FILE);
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
                "expected global declaration",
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
    let kind = match parser.nth(0) {
        Some(SyntaxKind::CONST_KW) => SyntaxKind::CONST_DEC,
        Some(SyntaxKind::ENUM_KW) => SyntaxKind::ENUM_DEC,
        Some(SyntaxKind::STRUCT_KW) => SyntaxKind::STRUCT_DEC,
        _ => return,
    };
    let marker = parser.start();
    let mut nesting = Vec::new();
    loop {
        let Some(token) = parser.nth(0) else { break };
        if nesting.is_empty() && matches!(token, SyntaxKind::NEWLINE | SyntaxKind::R_BRACE) {
            break;
        }
        let before = parser.position();
        match token {
            SyntaxKind::L_PAREN => nesting.push(SyntaxKind::R_PAREN),
            SyntaxKind::L_BRACKET => nesting.push(SyntaxKind::R_BRACKET),
            SyntaxKind::L_BRACE => nesting.push(SyntaxKind::R_BRACE),
            SyntaxKind::R_PAREN | SyntaxKind::R_BRACKET | SyntaxKind::R_BRACE => {
                if nesting.last() == Some(&token) {
                    nesting.pop();
                }
            }
            _ => {}
        }
        parser.bump();
        parser.assert_progress(before);
    }
    marker.complete(parser, kind);
}

pub fn module(parser: &mut Parser<'_>) {
    let marker = parser.start();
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

fn param_list(parser: &mut Parser<'_>) {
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
    parser.expect(SyntaxKind::R_PAREN);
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
    parser.expect(SyntaxKind::R_PAREN);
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
            SyntaxKind::L_BRACE => depth += 1,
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
