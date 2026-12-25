use crate::{
    SyntaxKind,
    parser::{CompletedMarker, Parser, TokenSet},
};

const EXPR_RECOVERY: TokenSet = TokenSet::new(&[
    SyntaxKind::COMMA,
    SyntaxKind::R_PAREN,
    SyntaxKind::R_BRACKET,
    SyntaxKind::R_BRACE,
    SyntaxKind::COLON,
    SyntaxKind::SEMICOLON,
    SyntaxKind::NEWLINE,
]);

const BP_DUP: u8 = 130;
const BP_PREFIX: u8 = 120;
const BP_MULT: u8 = 110;
const BP_ADD: u8 = 100;
const BP_SHIFT: u8 = 90;
const BP_AND: u8 = 80;
const BP_XOR: u8 = 70;
const BP_OR: u8 = 60;
const BP_REDUCTION: u8 = 55;
const BP_COMPARE: u8 = 50;
const BP_LOGICAL_AND: u8 = 40;
const BP_LOGICAL_OR: u8 = 30;
const BP_TERNARY: u8 = 20;

pub fn expr(parser: &mut Parser<'_>) -> CompletedMarker {
    expr_bp(parser, 0)
}

/// Parses an expression stopping before comparison operators (`<`, `>`, `<=`, `>=`, `==`, `!=`),
/// used inside angle-bracketed type syntax like `fixed<INT, FRAC>`.
pub(crate) fn expr_no_compare(parser: &mut Parser<'_>) -> CompletedMarker {
    expr_bp(parser, BP_COMPARE + 1)
}

fn expr_bp(parser: &mut Parser<'_>, min_bp: u8) -> CompletedMarker {
    let mut lhs = prefix(parser);
    while let Some(operator) = parser.nth_skip_nls(0) {
        if operator == SyntaxKind::X_OPEN {
            if BP_DUP < min_bp {
                break;
            }
            let marker = lhs.precede(parser);
            parser.eat_nls();
            parser.bump();
            parser.eat_nls();
            expr_bp(parser, 0);
            parser.eat_nls_before(SyntaxKind::R_BRACE);
            parser.expect_close(SyntaxKind::R_BRACE, TokenSet::default());
            lhs = marker.complete(parser, SyntaxKind::DUP_EXPR);
            continue;
        }

        if operator == SyntaxKind::QUESTION {
            if BP_TERNARY < min_bp {
                break;
            }
            let marker = lhs.precede(parser);
            parser.eat_nls();
            parser.bump();
            parser.eat_nls();
            expr_bp(parser, 0);
            parser.eat_nls_before(SyntaxKind::COLON);
            parser.expect(SyntaxKind::COLON);
            parser.eat_nls();
            expr_bp(parser, BP_TERNARY);
            lhs = marker.complete(parser, SyntaxKind::TERNARY_EXPR);
            continue;
        }

        let Some((left_bp, right_bp)) = infix_binding_power(operator) else {
            break;
        };
        if matches!(operator, SyntaxKind::PLUS | SyntaxKind::MINUS)
            && parser.nth_skip_nls(1) == Some(SyntaxKind::COLON)
        {
            break;
        }
        if left_bp < min_bp {
            break;
        }

        let marker = lhs.precede(parser);
        parser.eat_nls();
        parser.bump();
        parser.eat_nls();
        expr_bp(parser, right_bp);
        lhs = marker.complete(parser, SyntaxKind::BIN_EXPR);
    }
    lhs
}

fn prefix(parser: &mut Parser<'_>) -> CompletedMarker {
    match parser.nth(0) {
        Some(SyntaxKind::TILDE | SyntaxKind::BANG | SyntaxKind::MINUS) => {
            let marker = parser.start();
            parser.bump();
            parser.eat_nls();
            expr_bp(parser, BP_PREFIX);
            marker.complete(parser, SyntaxKind::PREFIX_EXPR)
        }
        Some(SyntaxKind::PIPE | SyntaxKind::AMP | SyntaxKind::CARET) => {
            let marker = parser.start();
            parser.bump();
            parser.eat_nls();
            expr_bp(parser, BP_REDUCTION);
            marker.complete(parser, SyntaxKind::PREFIX_EXPR)
        }
        Some(SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID) => {
            if parser.nth(1) == Some(SyntaxKind::L_PAREN) {
                call_expr(parser)
            } else {
                signal(parser)
            }
        }
        Some(
            SyntaxKind::HEX
            | SyntaxKind::BIN
            | SyntaxKind::DEC
            | SyntaxKind::REAL
            | SyntaxKind::INT
            | SyntaxKind::STRING,
        ) => literal(parser),
        Some(SyntaxKind::FUNCTION_ID) => function(parser),
        Some(SyntaxKind::LT) => struct_const(parser),
        Some(SyntaxKind::L_PAREN) => group_expr(parser),
        Some(SyntaxKind::C_OPEN) => concat_expr(parser),
        Some(SyntaxKind::L_BRACE) => array_expr(parser),
        _ => {
            let marker = parser.start();
            parser.error("expected expression", parser.current_range());
            if !parser.at_eof() && !parser.at_ts(EXPR_RECOVERY) {
                parser.bump();
            }
            marker.complete(parser, SyntaxKind::ERROR)
        }
    }
}

fn infix_binding_power(kind: SyntaxKind) -> Option<(u8, u8)> {
    let binding_power = match kind {
        SyntaxKind::STAR | SyntaxKind::SLASH => BP_MULT,
        SyntaxKind::PLUS | SyntaxKind::MINUS => BP_ADD,
        SyntaxKind::SHR | SyntaxKind::SHL | SyntaxKind::SHR_ARITH | SyntaxKind::SHL_ARITH => {
            BP_SHIFT
        }
        SyntaxKind::AMP => BP_AND,
        SyntaxKind::CARET => BP_XOR,
        SyntaxKind::PIPE => BP_OR,
        SyntaxKind::LT
        | SyntaxKind::GT
        | SyntaxKind::EQ_EQ
        | SyntaxKind::NOT_EQ
        | SyntaxKind::GE
        | SyntaxKind::LE => BP_COMPARE,
        SyntaxKind::AND_AND => BP_LOGICAL_AND,
        SyntaxKind::OR_OR => BP_LOGICAL_OR,
        _ => return None,
    };
    Some((binding_power, binding_power + 1))
}

fn literal(parser: &mut Parser<'_>) -> CompletedMarker {
    let marker = parser.start();
    parser.bump();
    marker.complete(parser, SyntaxKind::LITERAL)
}

fn group_expr(parser: &mut Parser<'_>) -> CompletedMarker {
    let marker = parser.start();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    expr(parser);
    parser.eat_nls_before(SyntaxKind::R_PAREN);
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::default());
    marker.complete(parser, SyntaxKind::GROUP_EXPR)
}

fn concat_expr(parser: &mut Parser<'_>) -> CompletedMarker {
    let marker = parser.start();
    parser.expect(SyntaxKind::C_OPEN);
    parse_expr_list(parser, SyntaxKind::R_BRACE);
    parser.expect_close(SyntaxKind::R_BRACE, TokenSet::default());
    marker.complete(parser, SyntaxKind::CONCAT_EXPR)
}

fn array_expr(parser: &mut Parser<'_>) -> CompletedMarker {
    let marker = parser.start();
    parser.expect(SyntaxKind::L_BRACE);
    parse_expr_list(parser, SyntaxKind::R_BRACE);
    parser.expect_close(SyntaxKind::R_BRACE, TokenSet::default());
    marker.complete(parser, SyntaxKind::ARRAY_EXPR)
}

fn parse_expr_list(parser: &mut Parser<'_>, close: SyntaxKind) {
    parser.eat_nls();
    while !parser.at_eof() && !parser.at(close) {
        let before = parser.position();
        expr(parser);
        if parser.at_skip_nls(close) {
            parser.eat_nls();
            break;
        }
        if !parser.at_skip_nls(SyntaxKind::COMMA) {
            break;
        }
        parser.eat_nls();
        parser.eat(SyntaxKind::COMMA);
        parser.eat_nls();
        if parser.at(close) || parser.position() == before {
            break;
        }
    }
}

pub(crate) fn function(parser: &mut Parser<'_>) -> CompletedMarker {
    let marker = parser.start();
    parser.expect(SyntaxKind::FUNCTION_ID);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_PAREN) {
        let before = parser.position();
        if parser.at(SyntaxKind::REAL) {
            literal(parser);
        } else {
            expr(parser);
        }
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
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::default());
    marker.complete(parser, SyntaxKind::FUNCTION_CALL)
}

pub(crate) fn call_expr(parser: &mut Parser<'_>) -> CompletedMarker {
    let marker = parser.start();
    super::types::name(parser);
    parser.expect(SyntaxKind::L_PAREN);
    parse_expr_list(parser, SyntaxKind::R_PAREN);
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::default());
    marker.complete(parser, SyntaxKind::CALL_EXPR)
}

fn struct_const(parser: &mut Parser<'_>) -> CompletedMarker {
    let marker = parser.start();
    super::types::struct_type(parser);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    while !parser.at_eof() && parser.at(SyntaxKind::DOT) {
        let before = parser.position();
        struct_member_const(parser);
        if parser.at_skip_nls(SyntaxKind::R_PAREN) {
            parser.eat_nls();
            break;
        }
        if parser.at_skip_nls(SyntaxKind::COMMA) {
            parser.eat_nls();
            parser.eat(SyntaxKind::COMMA);
            parser.eat_nls();
        } else {
            break;
        }
        if parser.position() == before {
            break;
        }
    }
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::default());
    marker.complete(parser, SyntaxKind::STRUCT_CONST)
}

fn struct_member_const(parser: &mut Parser<'_>) -> CompletedMarker {
    let marker = parser.start();
    parser.expect(SyntaxKind::DOT);
    if matches!(
        parser.nth(0),
        Some(SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID)
    ) {
        super::types::name(parser);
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
    marker.complete(parser, SyntaxKind::STRUCT_MEMBER_CONST)
}

pub(crate) fn signal(parser: &mut Parser<'_>) -> CompletedMarker {
    let marker = parser.start();
    super::types::name(parser);
    if parser.at_skip_nls(SyntaxKind::L_BRACKET) {
        parser.eat_nls();
        bit_selection(parser);
    }
    while parser.at_skip_nls(SyntaxKind::DOT) {
        if parser.nth_skip_nls(2) == Some(SyntaxKind::L_PAREN) {
            break;
        }
        parser.eat_nls();
        parser.expect(SyntaxKind::DOT);
        parser.eat_nls();
        super::types::name(parser);
        if parser.at_skip_nls(SyntaxKind::L_BRACKET) {
            parser.eat_nls();
            bit_selection(parser);
        }
    }
    marker.complete(parser, SyntaxKind::SIGNAL)
}

fn bit_selection(parser: &mut Parser<'_>) -> CompletedMarker {
    let marker = parser.start();
    loop {
        if !parser.at(SyntaxKind::L_BRACKET) {
            break;
        }
        if bit_selection_part(parser) {
            break;
        }
        if !parser.at_skip_nls(SyntaxKind::L_BRACKET) {
            break;
        }
        parser.eat_nls();
    }
    marker.complete(parser, SyntaxKind::BIT_SELECTION)
}

fn bit_selection_part(parser: &mut Parser<'_>) -> bool {
    let marker = parser.start();
    parser.expect(SyntaxKind::L_BRACKET);
    parser.eat_nls();
    expr(parser);
    parser.eat_nls();
    let node_kind = match parser.nth(0) {
        Some(SyntaxKind::COLON) => {
            parser.bump();
            parser.eat_nls();
            expr(parser);
            parser.eat_nls();
            parser.expect_close(SyntaxKind::R_BRACKET, TokenSet::default());
            SyntaxKind::BIT_SELECTOR_CONST
        }
        Some(SyntaxKind::PLUS | SyntaxKind::MINUS)
            if parser.nth_skip_nls(1) == Some(SyntaxKind::COLON) =>
        {
            parser.bump();
            parser.eat_nls();
            parser.expect(SyntaxKind::COLON);
            parser.eat_nls();
            expr(parser);
            parser.eat_nls();
            parser.expect_close(SyntaxKind::R_BRACKET, TokenSet::default());
            SyntaxKind::BIT_SELECTOR_FIX_WIDTH
        }
        _ => {
            parser.expect_close(SyntaxKind::R_BRACKET, TokenSet::default());
            SyntaxKind::ARRAY_INDEX
        }
    };
    marker.complete(parser, node_kind);
    node_kind != SyntaxKind::ARRAY_INDEX
}
