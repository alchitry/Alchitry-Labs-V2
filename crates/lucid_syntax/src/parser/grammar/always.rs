use crate::{
    SyntaxKind,
    parser::{Parser, TokenSet},
};

use super::{expr, stats};

const ALWAYS_RECOVERY: TokenSet = TokenSet::new(&[
    SyntaxKind::NEWLINE,
    SyntaxKind::SEMICOLON,
    SyntaxKind::R_BRACE,
    SyntaxKind::SIG_KW,
    SyntaxKind::SIGNED_KW,
    SyntaxKind::IF_KW,
    SyntaxKind::CASE_KW,
    SyntaxKind::REPEAT_KW,
    SyntaxKind::FUNCTION_ID,
    SyntaxKind::TYPE_ID,
    SyntaxKind::CONST_ID,
    SyntaxKind::SPACE_ID,
]);

pub(crate) fn always_block(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::ALWAYS_KW);
    parser.eat_nls();
    block(parser);
    marker.complete(parser, SyntaxKind::ALWAYS_BLOCK);
}

fn block(parser: &mut Parser<'_>) {
    let marker = parser.start();
    if parser.eat(SyntaxKind::L_BRACE) {
        while !parser.at_eof() && !parser.at(SyntaxKind::R_BRACE) {
            let before = parser.position();
            if parser.eat(SyntaxKind::NEWLINE) {
                parser.assert_progress(before);
                continue;
            }
            always_stat(parser);
            if parser.position() == before && !parser.at(SyntaxKind::R_BRACE) {
                parser.recover_balanced("expected always statement", ALWAYS_RECOVERY, true);
                if parser.position() == before && !parser.at_eof() {
                    parser.bump();
                }
            }
            parser.assert_progress(before);
        }
        parser.expect(SyntaxKind::R_BRACE);
    } else {
        always_stat(parser);
    }
    marker.complete(parser, SyntaxKind::BLOCK);
}

fn always_stat(parser: &mut Parser<'_>) {
    match parser.nth(0) {
        Some(SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID) => {
            assign_stat(parser)
        }
        Some(SyntaxKind::FUNCTION_ID) => function_stat(parser),
        Some(SyntaxKind::SIG_KW | SyntaxKind::SIGNED_KW) => stats::sig_dec(parser),
        Some(SyntaxKind::IF_KW) => if_stat(parser),
        Some(SyntaxKind::CASE_KW) => case_stat(parser),
        Some(SyntaxKind::REPEAT_KW) => repeat_stat(parser),
        _ => parser.recover_balanced("unexpected always statement", ALWAYS_RECOVERY, true),
    }
}

pub(crate) fn assign_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    expr::signal(parser);
    if parser.at_skip_nls(SyntaxKind::EQ) {
        parser.eat_nls();
    }
    parser.expect(SyntaxKind::EQ);
    parser.eat_nls();
    expr::expr(parser);
    stats::semi(parser);
    marker.complete(parser, SyntaxKind::ASSIGN_STAT);
}

pub(crate) fn function_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    expr::function(parser);
    stats::semi(parser);
    marker.complete(parser, SyntaxKind::FUNCTION_STAT);
}

fn if_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::IF_KW);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    expr::expr(parser);
    parser.eat_nls_before(SyntaxKind::R_PAREN);
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::L_BRACE]));
    parser.eat_nls();
    block(parser);
    if parser.at_skip_nls(SyntaxKind::ELSE_KW) {
        parser.eat_nls();
        else_stat(parser);
    }
    marker.complete(parser, SyntaxKind::IF_STAT);
}

fn else_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::ELSE_KW);
    parser.eat_nls();
    block(parser);
    marker.complete(parser, SyntaxKind::ELSE_STAT);
}

fn repeat_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::REPEAT_KW);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_PAREN) {
        let before = parser.position();
        expr::expr(parser);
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
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::L_BRACE]));
    parser.eat_nls();
    block(parser);
    marker.complete(parser, SyntaxKind::REPEAT_STAT);
}

fn case_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::CASE_KW);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    expr::expr(parser);
    parser.eat_nls_before(SyntaxKind::R_PAREN);
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::L_BRACE]));
    parser.eat_nls();
    parser.expect(SyntaxKind::L_BRACE);
    parser.eat_nls();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_BRACE) {
        let before = parser.position();
        case_elem(parser);
        parser.eat_nls();
        if parser.position() == before {
            parser.recover_balanced("expected case element", ALWAYS_RECOVERY, true);
            if parser.position() == before && !parser.at_eof() {
                parser.bump();
            }
        }
        parser.assert_progress(before);
    }
    parser.expect(SyntaxKind::R_BRACE);
    marker.complete(parser, SyntaxKind::CASE_STAT);
}

fn case_elem(parser: &mut Parser<'_>) {
    let marker = parser.start();
    if !parser.eat(SyntaxKind::DEFAULT_KW) {
        expr::expr(parser);
    }
    parser.expect(SyntaxKind::COLON);
    case_block(parser);
    marker.complete(parser, SyntaxKind::CASE_ELEM);
}

fn case_block(parser: &mut Parser<'_>) {
    let marker = parser.start();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_BRACE) {
        let before = parser.position();
        if case_label_follows(parser) {
            break;
        }
        if parser.eat(SyntaxKind::NEWLINE) {
            parser.assert_progress(before);
            continue;
        }
        if case_junk_follows(parser) && !assignment_follows(parser) {
            case_junk(parser);
            break;
        }
        let before = parser.position();
        always_stat(parser);
        if parser.position() == before {
            parser.recover_balanced("expected statement in case block", ALWAYS_RECOVERY, true);
            if parser.position() == before && !parser.at_eof() {
                parser.bump();
            }
        }
        parser.assert_progress(before);
    }
    marker.complete(parser, SyntaxKind::CASE_BLOCK);
}

pub(crate) fn case_label_follows(parser: &Parser<'_>) -> bool {
    let mut lookahead = parser.lookahead().peekable();
    let Some(first) = lookahead.next() else {
        return false;
    };
    if first == SyntaxKind::DEFAULT_KW {
        return lookahead.next() == Some(SyntaxKind::COLON);
    }
    if matches!(
        first,
        SyntaxKind::IF_KW
            | SyntaxKind::CASE_KW
            | SyntaxKind::REPEAT_KW
            | SyntaxKind::SIG_KW
            | SyntaxKind::SIGNED_KW
    ) {
        return false;
    }

    let mut nesting = Vec::new();
    match first {
        SyntaxKind::L_PAREN => nesting.push(SyntaxKind::R_PAREN),
        SyntaxKind::L_BRACKET => nesting.push(SyntaxKind::R_BRACKET),
        SyntaxKind::L_BRACE | SyntaxKind::C_OPEN | SyntaxKind::X_OPEN => {
            nesting.push(SyntaxKind::R_BRACE)
        }
        _ => {}
    }
    let mut ternaries = 0usize;
    let mut previous = first;
    let mut after_newline = false;
    for kind in lookahead {
        if !nesting.is_empty() {
            match kind {
                SyntaxKind::L_PAREN => nesting.push(SyntaxKind::R_PAREN),
                SyntaxKind::L_BRACKET => nesting.push(SyntaxKind::R_BRACKET),
                SyntaxKind::L_BRACE | SyntaxKind::C_OPEN | SyntaxKind::X_OPEN => {
                    nesting.push(SyntaxKind::R_BRACE)
                }
                SyntaxKind::R_PAREN | SyntaxKind::R_BRACKET | SyntaxKind::R_BRACE
                    if nesting.last() == Some(&kind) =>
                {
                    nesting.pop();
                }
                _ => {}
            }
            previous = kind;
            continue;
        }

        if kind == SyntaxKind::NEWLINE {
            after_newline = true;
            continue;
        }
        if after_newline {
            if !continues_expression_after_newline(previous, kind) {
                return false;
            }
            after_newline = false;
        }

        match kind {
            SyntaxKind::COLON if ternaries > 0 => ternaries -= 1,
            SyntaxKind::COLON => return true,
            SyntaxKind::QUESTION => ternaries += 1,
            SyntaxKind::L_PAREN => nesting.push(SyntaxKind::R_PAREN),
            SyntaxKind::L_BRACKET => nesting.push(SyntaxKind::R_BRACKET),
            SyntaxKind::L_BRACE | SyntaxKind::C_OPEN | SyntaxKind::X_OPEN => {
                nesting.push(SyntaxKind::R_BRACE)
            }
            SyntaxKind::COMMA | SyntaxKind::SEMICOLON | SyntaxKind::R_BRACE => return false,
            _ => {}
        }
        previous = kind;
    }
    false
}

fn continues_expression_after_newline(previous: SyntaxKind, next: SyntaxKind) -> bool {
    matches!(
        previous,
        SyntaxKind::STAR
            | SyntaxKind::SLASH
            | SyntaxKind::PLUS
            | SyntaxKind::MINUS
            | SyntaxKind::SHR
            | SyntaxKind::SHL
            | SyntaxKind::SHR_ARITH
            | SyntaxKind::SHL_ARITH
            | SyntaxKind::AMP
            | SyntaxKind::CARET
            | SyntaxKind::PIPE
            | SyntaxKind::LT
            | SyntaxKind::GT
            | SyntaxKind::EQ_EQ
            | SyntaxKind::NOT_EQ
            | SyntaxKind::GE
            | SyntaxKind::LE
            | SyntaxKind::AND_AND
            | SyntaxKind::OR_OR
            | SyntaxKind::QUESTION
            | SyntaxKind::COLON
            | SyntaxKind::TILDE
            | SyntaxKind::BANG
            | SyntaxKind::X_OPEN
    ) || matches!(
        next,
        SyntaxKind::STAR
            | SyntaxKind::SLASH
            | SyntaxKind::PLUS
            | SyntaxKind::MINUS
            | SyntaxKind::SHR
            | SyntaxKind::SHL
            | SyntaxKind::SHR_ARITH
            | SyntaxKind::SHL_ARITH
            | SyntaxKind::AMP
            | SyntaxKind::CARET
            | SyntaxKind::PIPE
            | SyntaxKind::LT
            | SyntaxKind::GT
            | SyntaxKind::EQ_EQ
            | SyntaxKind::NOT_EQ
            | SyntaxKind::GE
            | SyntaxKind::LE
            | SyntaxKind::AND_AND
            | SyntaxKind::OR_OR
            | SyntaxKind::QUESTION
            | SyntaxKind::X_OPEN
            | SyntaxKind::DOT
            | SyntaxKind::L_BRACKET
    ) || previous == SyntaxKind::FUNCTION_ID && next == SyntaxKind::L_PAREN
}

pub(crate) fn case_junk_follows(parser: &Parser<'_>) -> bool {
    let Some(text) = parser.nth_text(0) else {
        return false;
    };
    let mut chars = text.chars();
    let Some(character) = chars.next() else {
        return false;
    };
    chars.next().is_none()
        && text.encode_utf16().count() == 1
        && (character.is_alphanumeric() || character == '$')
}

pub(crate) fn assignment_follows(parser: &Parser<'_>) -> bool {
    let mut nesting = Vec::new();
    for kind in parser.lookahead() {
        if nesting.is_empty() {
            match kind {
                SyntaxKind::EQ => return true,
                SyntaxKind::NEWLINE | SyntaxKind::SEMICOLON | SyntaxKind::R_BRACE => return false,
                SyntaxKind::L_PAREN => nesting.push(SyntaxKind::R_PAREN),
                SyntaxKind::L_BRACKET => nesting.push(SyntaxKind::R_BRACKET),
                SyntaxKind::L_BRACE | SyntaxKind::C_OPEN | SyntaxKind::X_OPEN => {
                    nesting.push(SyntaxKind::R_BRACE)
                }
                _ => {}
            }
        } else {
            match kind {
                SyntaxKind::L_PAREN => nesting.push(SyntaxKind::R_PAREN),
                SyntaxKind::L_BRACKET => nesting.push(SyntaxKind::R_BRACKET),
                SyntaxKind::L_BRACE | SyntaxKind::C_OPEN | SyntaxKind::X_OPEN => {
                    nesting.push(SyntaxKind::R_BRACE)
                }
                SyntaxKind::R_PAREN | SyntaxKind::R_BRACKET | SyntaxKind::R_BRACE
                    if nesting.last() == Some(&kind) =>
                {
                    nesting.pop();
                }
                _ => {}
            }
        }
    }
    false
}

pub(crate) fn case_junk(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.bump();
    parser.eat_nls();
    marker.complete(parser, SyntaxKind::CASE_JUNK);
}
