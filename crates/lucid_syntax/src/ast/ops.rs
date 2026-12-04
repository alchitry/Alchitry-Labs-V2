use crate::{SyntaxKind, SyntaxToken};

use super::{BinExpr, Expr, PrefixExpr, support};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinOp {
    Multiply,
    Divide,
    Add,
    Subtract,
    ShiftRight,
    ShiftLeft,
    ShiftRightArithmetic,
    ShiftLeftArithmetic,
    BitAnd,
    BitXor,
    BitOr,
    LessThan,
    GreaterThan,
    Equal,
    NotEqual,
    GreaterEqual,
    LessEqual,
    LogicalAnd,
    LogicalOr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrefixOp {
    Invert,
    Not,
    Negate,
    ReduceOr,
    ReduceAnd,
    ReduceXor,
}

impl BinExpr {
    pub fn op(&self) -> Option<BinOp> {
        let token = operator_token(self.syntax(), |kind| {
            matches!(
                kind,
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
            )
        })?;
        Some(match token.kind() {
            SyntaxKind::STAR => BinOp::Multiply,
            SyntaxKind::SLASH => BinOp::Divide,
            SyntaxKind::PLUS => BinOp::Add,
            SyntaxKind::MINUS => BinOp::Subtract,
            SyntaxKind::SHR => BinOp::ShiftRight,
            SyntaxKind::SHL => BinOp::ShiftLeft,
            SyntaxKind::SHR_ARITH => BinOp::ShiftRightArithmetic,
            SyntaxKind::SHL_ARITH => BinOp::ShiftLeftArithmetic,
            SyntaxKind::AMP => BinOp::BitAnd,
            SyntaxKind::CARET => BinOp::BitXor,
            SyntaxKind::PIPE => BinOp::BitOr,
            SyntaxKind::LT => BinOp::LessThan,
            SyntaxKind::GT => BinOp::GreaterThan,
            SyntaxKind::EQ_EQ => BinOp::Equal,
            SyntaxKind::NOT_EQ => BinOp::NotEqual,
            SyntaxKind::GE => BinOp::GreaterEqual,
            SyntaxKind::LE => BinOp::LessEqual,
            SyntaxKind::AND_AND => BinOp::LogicalAnd,
            SyntaxKind::OR_OR => BinOp::LogicalOr,
            _ => return None,
        })
    }

    pub fn lhs(&self) -> Option<Expr> {
        self.exprs().next()
    }

    pub fn rhs(&self) -> Option<Expr> {
        self.exprs().nth(1)
    }
}

impl PrefixExpr {
    pub fn op(&self) -> Option<PrefixOp> {
        let token = operator_token(self.syntax(), |kind| {
            matches!(
                kind,
                SyntaxKind::TILDE
                    | SyntaxKind::BANG
                    | SyntaxKind::MINUS
                    | SyntaxKind::PIPE
                    | SyntaxKind::AMP
                    | SyntaxKind::CARET
            )
        })?;
        Some(match token.kind() {
            SyntaxKind::TILDE => PrefixOp::Invert,
            SyntaxKind::BANG => PrefixOp::Not,
            SyntaxKind::MINUS => PrefixOp::Negate,
            SyntaxKind::PIPE => PrefixOp::ReduceOr,
            SyntaxKind::AMP => PrefixOp::ReduceAnd,
            SyntaxKind::CARET => PrefixOp::ReduceXor,
            _ => return None,
        })
    }

    pub fn operand(&self) -> Option<Expr> {
        self.expr()
    }
}

fn operator_token(
    node: &crate::SyntaxNode,
    predicate: impl Fn(SyntaxKind) -> bool,
) -> Option<SyntaxToken> {
    support::tokens(node).find(|token| predicate(token.kind()))
}
