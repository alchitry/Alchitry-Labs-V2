use rowan::TextRange;

use crate::{
    SyntaxKind,
    parser::{Parser, TokenSet},
};

use super::{
    expr::expr,
    items::{attributes, peek_after_attributes, skip_balanced_braces},
    types,
};

const STAT_RECOVERY: TokenSet = TokenSet::new(&[
    SyntaxKind::NEWLINE,
    SyntaxKind::SEMICOLON,
    SyntaxKind::R_BRACE,
    SyntaxKind::MODULE_KW,
    SyntaxKind::GLOBAL_KW,
    SyntaxKind::TESTBENCH_KW,
    SyntaxKind::CONST_KW,
    SyntaxKind::SIG_KW,
    SyntaxKind::SIGNED_KW,
    SyntaxKind::DFF_KW,
    SyntaxKind::ENUM_KW,
    SyntaxKind::STRUCT_KW,
    SyntaxKind::ALWAYS_KW,
    SyntaxKind::TEST_KW,
    SyntaxKind::FUN_KW,
    SyntaxKind::HASH,
    SyntaxKind::HASH_BRACKET,
    SyntaxKind::DOT,
    SyntaxKind::TYPE_ID,
    SyntaxKind::CONST_ID,
    SyntaxKind::SPACE_ID,
]);
const ASSIGN_BLOCK_RECOVERY: TokenSet = TokenSet::new(&[
    SyntaxKind::R_BRACE,
    SyntaxKind::NEWLINE,
    SyntaxKind::DFF_KW,
    SyntaxKind::SIGNED_KW,
    SyntaxKind::TYPE_ID,
    SyntaxKind::CONST_ID,
    SyntaxKind::SPACE_ID,
    SyntaxKind::DOT,
    SyntaxKind::HASH,
    SyntaxKind::HASH_BRACKET,
]);
const LIST_RECOVERY: TokenSet = TokenSet::new(&[
    SyntaxKind::COMMA,
    SyntaxKind::R_PAREN,
    SyntaxKind::R_BRACKET,
    SyntaxKind::R_BRACE,
]);

pub(crate) fn module_body(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::L_BRACE);
    while !parser.at_eof()
        && !parser.at(SyntaxKind::R_BRACE)
        && !matches!(
            parser.nth(0),
            Some(SyntaxKind::MODULE_KW | SyntaxKind::GLOBAL_KW | SyntaxKind::TESTBENCH_KW)
        )
    {
        let before = parser.position();
        if parser.eat(SyntaxKind::NEWLINE) {
            parser.assert_progress(before);
            continue;
        }
        stat(parser);
        if parser.position() == before && !parser.at_eof() && !parser.at(SyntaxKind::R_BRACE) {
            parser.recover_balanced("expected module statement", STAT_RECOVERY, true);
            if parser.position() == before && !parser.at_eof() {
                parser.bump();
            }
        }
        parser.assert_progress(before);
    }
    parser.expect(SyntaxKind::R_BRACE);
    marker.complete(parser, SyntaxKind::MODULE_BODY);
}

fn stat(parser: &mut Parser<'_>) {
    match parser.nth(0) {
        Some(SyntaxKind::CONST_KW) => const_dec(parser),
        Some(SyntaxKind::SIG_KW) => sig_dec(parser),
        Some(SyntaxKind::DFF_KW) => dff_dec(parser),
        Some(SyntaxKind::SIGNED_KW) if parser.nth_skip_nls(1) == Some(SyntaxKind::DFF_KW) => {
            dff_dec(parser)
        }
        Some(SyntaxKind::SIGNED_KW) => sig_dec(parser),
        Some(SyntaxKind::ENUM_KW) => enum_dec(parser),
        Some(SyntaxKind::STRUCT_KW) => struct_dec(parser),
        Some(SyntaxKind::ALWAYS_KW) => super::always::always_block(parser),
        Some(SyntaxKind::HASH | SyntaxKind::DOT) => assign_block(parser),
        Some(SyntaxKind::HASH_BRACKET) => match peek_after_attributes(parser) {
            Some(SyntaxKind::DFF_KW | SyntaxKind::SIGNED_KW) => dff_dec(parser),
            Some(SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID) => {
                module_inst(parser)
            }
            _ => {
                let marker = parser.start();
                attributes(parser);
                parser.error(
                    "Attributes '#[...]' are only allowed before modules, dffs, and module instances.",
                    parser.current_range(),
                );
                marker.complete(parser, SyntaxKind::ERROR);
            }
        },
        Some(SyntaxKind::TEST_KW | SyntaxKind::FUN_KW) => unsupported_test_or_fun(parser),
        Some(SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID) => {
            module_inst(parser)
        }
        _ => parser.recover_balanced("unexpected token in module body", STAT_RECOVERY, true),
    }
}

pub(crate) fn const_dec(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::CONST_KW);
    parser.eat_nls();
    types::name(parser);
    parser.eat_nls();
    parser.expect(SyntaxKind::EQ);
    parser.eat_nls();
    expr(parser);
    semi(parser);
    marker.complete(parser, SyntaxKind::CONST_DEC);
}

pub(crate) fn sig_dec(parser: &mut Parser<'_>) {
    let marker = parser.start();
    if parser.eat(SyntaxKind::SIGNED_KW) {
        parser.eat_nls();
    }
    parser.expect(SyntaxKind::SIG_KW);
    parser.eat_nls();
    types::name(parser);
    types::signal_width(parser);
    if parser.at_skip_nls(SyntaxKind::EQ) {
        parser.eat_nls();
        parser.expect(SyntaxKind::EQ);
        parser.eat_nls();
        expr(parser);
    }
    semi(parser);
    marker.complete(parser, SyntaxKind::SIG_DEC);
}

fn dff_dec(parser: &mut Parser<'_>) {
    let marker = parser.start();
    attributes(parser);
    if parser.eat(SyntaxKind::SIGNED_KW) {
        parser.eat_nls();
    }
    parser.expect(SyntaxKind::DFF_KW);
    parser.eat_nls();
    types::name(parser);
    types::signal_width(parser);
    if parser.at_skip_nls(SyntaxKind::L_PAREN) {
        parser.eat_nls();
        inst_cons(parser);
    }
    semi(parser);
    marker.complete(parser, SyntaxKind::DFF_DEC);
}

pub(crate) fn enum_dec(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::ENUM_KW);
    parser.eat_nls();
    types::name(parser);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_BRACE);
    parser.eat_nls();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_BRACE) {
        let before = parser.position();
        types::name(parser);
        parser.eat_nls();
        if !parser.eat(SyntaxKind::COMMA) {
            break;
        }
        parser.eat_nls();
        if parser.at(SyntaxKind::R_BRACE) || parser.position() == before {
            break;
        }
    }
    parser.expect_close(SyntaxKind::R_BRACE, TokenSet::default());
    semi(parser);
    marker.complete(parser, SyntaxKind::ENUM_DEC);
}

pub(crate) fn struct_dec(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::STRUCT_KW);
    parser.eat_nls();
    types::name(parser);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_BRACE);
    parser.eat_nls();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_BRACE) {
        let before = parser.position();
        struct_member(parser);
        parser.eat_nls();
        if !parser.eat(SyntaxKind::COMMA) {
            break;
        }
        parser.eat_nls();
        if parser.at(SyntaxKind::R_BRACE) || parser.position() == before {
            break;
        }
    }
    parser.expect_close(SyntaxKind::R_BRACE, TokenSet::default());
    semi(parser);
    marker.complete(parser, SyntaxKind::STRUCT_DEC);
}

fn struct_member(parser: &mut Parser<'_>) {
    let marker = parser.start();
    if parser.eat(SyntaxKind::SIGNED_KW) {
        parser.eat_nls();
    }
    if types::fixed_type_follows(parser) {
        types::fixed_type(parser);
        parser.eat_nls();
    } else if types::float_type_follows_in_struct(parser) {
        types::float_type(parser);
        parser.eat_nls();
    }
    types::name(parser);
    types::signal_width(parser);
    marker.complete(parser, SyntaxKind::STRUCT_MEMBER);
}

pub(crate) fn module_inst(parser: &mut Parser<'_>) {
    let marker = parser.start();
    attributes(parser);
    types::name(parser);
    parser.eat_nls();
    types::name(parser);
    while parser.at_skip_nls(SyntaxKind::L_BRACKET) {
        parser.eat_nls();
        types::array_size(parser);
    }
    if parser.at_skip_nls(SyntaxKind::L_PAREN) {
        parser.eat_nls();
        inst_cons(parser);
    }
    semi(parser);
    marker.complete(parser, SyntaxKind::MODULE_INST);
}

fn inst_cons(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::L_PAREN);
    if parser.at_skip_nls(SyntaxKind::R_PAREN)
        || parser.at_skip_nls(SyntaxKind::HASH)
        || parser.at_skip_nls(SyntaxKind::DOT)
    {
        parser.eat_nls();
    }
    while !parser.at_eof() && !parser.at(SyntaxKind::R_PAREN) {
        let before = parser.position();
        if is_connection_start(parser) {
            connection(parser);
        } else {
            parser.recover_balanced("expected connection", LIST_RECOVERY, true);
        }
        if parser.at_skip_nls(SyntaxKind::COMMA) || parser.at_skip_nls(SyntaxKind::R_PAREN) {
            parser.eat_nls();
        } else if parser.at(SyntaxKind::NEWLINE) {
            break;
        }
        if parser.eat(SyntaxKind::COMMA) {
            parser.eat_nls();
        }
        if parser.at(SyntaxKind::R_PAREN) || parser.position() == before {
            break;
        }
        if !is_connection_start(parser) {
            break;
        }
    }
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::default());
    marker.complete(parser, SyntaxKind::INST_CONS);
}

fn assign_block(parser: &mut Parser<'_>) {
    let marker = parser.start();
    con_list(parser);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_BRACE);
    while !parser.at_eof() && !parser.at(SyntaxKind::R_BRACE) {
        let before = parser.position();
        if parser.eat(SyntaxKind::NEWLINE) {
            parser.assert_progress(before);
            continue;
        }
        match parser.nth(0) {
            Some(SyntaxKind::DFF_KW | SyntaxKind::SIGNED_KW) => dff_dec(parser),
            Some(SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID) => {
                module_inst(parser)
            }
            Some(SyntaxKind::HASH | SyntaxKind::DOT) => assign_block(parser),
            Some(SyntaxKind::HASH_BRACKET) => match peek_after_attributes(parser) {
                Some(SyntaxKind::DFF_KW | SyntaxKind::SIGNED_KW) => dff_dec(parser),
                Some(SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID) => {
                    module_inst(parser)
                }
                _ => {
                    let err_marker = parser.start();
                    attributes(parser);
                    parser.error(
                        "Attributes '#[...]' inside connection blocks are only allowed before dffs and module instances.",
                        parser.current_range(),
                    );
                    err_marker.complete(parser, SyntaxKind::ERROR);
                }
            },
            _ => parser.recover_balanced(
                "unexpected token in assignment block",
                ASSIGN_BLOCK_RECOVERY,
                true,
            ),
        }
        if parser.position() == before && !parser.at(SyntaxKind::R_BRACE) {
            parser.bump();
        }
        parser.assert_progress(before);
    }
    parser.expect(SyntaxKind::R_BRACE);
    marker.complete(parser, SyntaxKind::ASSIGN_BLOCK);
}

fn con_list(parser: &mut Parser<'_>) {
    let marker = parser.start();
    connection(parser);
    while parser.at_skip_nls(SyntaxKind::COMMA) {
        parser.eat_nls();
        parser.bump();
        parser.eat_nls();
        if !is_connection_start(parser) {
            break;
        }
        connection(parser);
    }
    if parser.at_skip_nls(SyntaxKind::COMMA) {
        parser.eat_nls();
        parser.bump();
    }
    marker.complete(parser, SyntaxKind::CON_LIST);
}

fn connection(parser: &mut Parser<'_>) {
    match parser.nth(0) {
        Some(SyntaxKind::HASH) => param_con(parser),
        Some(SyntaxKind::DOT) => sig_con(parser),
        _ => parser.recover_balanced("expected connection", LIST_RECOVERY, true),
    }
}

fn param_con(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::HASH);
    connection_value(parser);
    marker.complete(parser, SyntaxKind::PARAM_CON);
}

fn sig_con(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::DOT);
    connection_value(parser);
    marker.complete(parser, SyntaxKind::SIG_CON);
}

fn connection_value(parser: &mut Parser<'_>) {
    if matches!(
        parser.nth(0),
        Some(SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID)
    ) {
        types::name(parser);
        parser.eat_nls_before(SyntaxKind::L_PAREN);
        if parser.eat(SyntaxKind::L_PAREN) {
            parser.eat_nls();
            if !parser.at(SyntaxKind::R_PAREN) {
                expr(parser);
                parser.eat_nls_before(SyntaxKind::R_PAREN);
            }
            parser.expect_close(SyntaxKind::R_PAREN, TokenSet::default());
        }
    }
}

fn is_connection_start(parser: &Parser<'_>) -> bool {
    matches!(parser.nth(0), Some(SyntaxKind::HASH | SyntaxKind::DOT))
}

pub(crate) fn semi(parser: &mut Parser<'_>) {
    if parser.at_skip_nls(SyntaxKind::SEMICOLON) {
        parser.eat_nls();
        parser.bump();
    } else if !parser.eat(SyntaxKind::NEWLINE) {
        if parser.at_skip_nls(SyntaxKind::R_BRACE) {
            return;
        }
        parser.recover_balanced(
            "expected newline or ';'",
            TokenSet::new(&[SyntaxKind::NEWLINE, SyntaxKind::SEMICOLON]),
            true,
        );
        if !parser.eat(SyntaxKind::SEMICOLON) {
            parser.eat(SyntaxKind::NEWLINE);
        }
    }
}

fn unsupported_test_or_fun(parser: &mut Parser<'_>) {
    let kind = parser.nth(0);
    let (message, recovery) = match kind {
        Some(SyntaxKind::TEST_KW) => (
            "test blocks are not supported; use a Python testbench",
            TokenSet::new(&[
                SyntaxKind::TEST_KW,
                SyntaxKind::FUN_KW,
                SyntaxKind::R_BRACE,
                SyntaxKind::SIG_KW,
                SyntaxKind::DFF_KW,
                SyntaxKind::CONST_KW,
                SyntaxKind::ENUM_KW,
                SyntaxKind::STRUCT_KW,
                SyntaxKind::ALWAYS_KW,
            ]),
        ),
        _ => (
            "fun blocks are not supported; use a Python testbench",
            TokenSet::new(&[
                SyntaxKind::TEST_KW,
                SyntaxKind::FUN_KW,
                SyntaxKind::R_BRACE,
                SyntaxKind::SIG_KW,
                SyntaxKind::DFF_KW,
                SyntaxKind::CONST_KW,
                SyntaxKind::ENUM_KW,
                SyntaxKind::STRUCT_KW,
                SyntaxKind::ALWAYS_KW,
            ]),
        ),
    };
    skip_unsupported(parser, message, recovery);
}

fn skip_unsupported(parser: &mut Parser<'_>, message: &str, recovery: TokenSet) {
    let marker = parser.start();
    let start = parser.current_offset();
    parser.bump();
    while !parser.at_eof()
        && !parser.at(SyntaxKind::L_BRACE)
        && !parser.at(SyntaxKind::R_BRACE)
        && !parser.at_ts(recovery)
    {
        parser.bump();
    }
    if parser.at(SyntaxKind::L_BRACE) {
        skip_balanced_braces(parser);
    }
    let end = parser.last_end().unwrap_or(start).max(start);
    parser.error_range(message, TextRange::new(start, end));
    marker.complete(parser, SyntaxKind::ERROR);
}
