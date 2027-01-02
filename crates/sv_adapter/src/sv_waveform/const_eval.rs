use std::collections::HashMap;

use astli::syntax::{SyntaxKind, tokenize};

use crate::syntax_util::clean_text;

pub(super) fn eval_sv_const_i128(
    expr: &str,
    env: &HashMap<String, u64>,
    pkg_env: &HashMap<(String, String), u64>,
) -> Option<i128> {
    let val = eval_sv_const_expr(expr, env, pkg_env)?;
    if !is_bare_unsigned_u64_literal(expr) && (val as i64) < 0 {
        Some(i128::from(val as i64))
    } else {
        Some(i128::from(val))
    }
}

fn is_bare_unsigned_u64_literal(expr: &str) -> bool {
    let sig: Vec<_> = tokenize(expr)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    let mut slice = sig.as_slice();
    while slice.len() >= 2
        && slice.first().is_some_and(|t| t.kind == SyntaxKind::L_PAREN)
        && slice.last().is_some_and(|t| t.kind == SyntaxKind::R_PAREN)
    {
        let mut depth = 0usize;
        let mut wraps_all = true;
        for (idx, tok) in slice.iter().enumerate() {
            match tok.kind {
                SyntaxKind::L_PAREN => depth += 1,
                SyntaxKind::R_PAREN => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 && idx + 1 < slice.len() {
                        wraps_all = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !wraps_all {
            break;
        }
        slice = &slice[1..slice.len() - 1];
    }
    match slice {
        [width_tok, based_tok]
            if width_tok.kind == SyntaxKind::INT_LITERAL
                && based_tok.kind == SyntaxKind::BASED_LITERAL =>
        {
            let width = parse_sv_number_literal(width_tok.text(expr));
            let base = based_tok.text(expr).to_ascii_lowercase();
            width == Some(64) && !base.starts_with("'s")
        }
        [single] if single.kind == SyntaxKind::BASED_LITERAL => {
            let text = single.text(expr).to_ascii_lowercase();
            text.starts_with("64'") && !text.starts_with("64's")
        }
        _ => false,
    }
}

/// Fallback token-based evaluator for scalar SystemVerilog constant expressions
/// (`1 << 0`, `4'b0001 << 2`, `IDLE | RUN`, `(1 << N) - 1`, `2 ** 4`, `$clog2(16)`,
/// `int'(3'd5)`, `pkg::BASE + 1`, etc.) used when `astli` CTFE is unavailable.
pub(crate) fn eval_sv_const_expr(
    expr: &str,
    env: &HashMap<String, u64>,
    pkg_env: &HashMap<(String, String), u64>,
) -> Option<u64> {
    let tokens: Vec<astli::syntax::Token> = tokenize(expr)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let mut parser = ConstExprParser {
        source: expr,
        tokens: &tokens,
        pos: 0,
        env,
        pkg_env,
    };
    let val = parser.parse_ternary()?;
    if parser.pos != parser.tokens.len() {
        return None;
    }
    Some(val)
}

struct ConstExprParser<'a> {
    source: &'a str,
    tokens: &'a [astli::syntax::Token],
    pos: usize,
    env: &'a HashMap<String, u64>,
    pkg_env: &'a HashMap<(String, String), u64>,
}

impl<'a> ConstExprParser<'a> {
    fn peek(&self) -> Option<SyntaxKind> {
        self.tokens.get(self.pos).map(|t| t.kind)
    }

    fn peek_at(&self, offset: usize) -> Option<SyntaxKind> {
        self.tokens.get(self.pos + offset).map(|t| t.kind)
    }

    fn bump(&mut self) -> Option<astli::syntax::Token> {
        let tok = *self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn parse_ternary(&mut self) -> Option<u64> {
        let cond = self.parse_logor()?;
        if self.peek() == Some(SyntaxKind::QUESTION) {
            self.bump();
            let then_v = self.parse_ternary()?;
            if self.peek() != Some(SyntaxKind::COLON) {
                return None;
            }
            self.bump();
            let else_v = self.parse_ternary()?;
            return Some(if cond != 0 { then_v } else { else_v });
        }
        Some(cond)
    }

    fn parse_logor(&mut self) -> Option<u64> {
        let mut lhs = self.parse_logand()?;
        while self.peek() == Some(SyntaxKind::PIPE_PIPE) {
            self.bump();
            let rhs = self.parse_logand()?;
            lhs = u64::from(lhs != 0 || rhs != 0);
        }
        Some(lhs)
    }

    fn parse_logand(&mut self) -> Option<u64> {
        let mut lhs = self.parse_bitor()?;
        while self.peek() == Some(SyntaxKind::AMP_AMP) {
            self.bump();
            let rhs = self.parse_bitor()?;
            lhs = u64::from(lhs != 0 && rhs != 0);
        }
        Some(lhs)
    }

    fn parse_bitor(&mut self) -> Option<u64> {
        let mut lhs = self.parse_bitxor()?;
        while self.peek() == Some(SyntaxKind::PIPE) {
            self.bump();
            let rhs = self.parse_bitxor()?;
            lhs |= rhs;
        }
        Some(lhs)
    }

    fn parse_bitxor(&mut self) -> Option<u64> {
        let mut lhs = self.parse_bitand()?;
        while self.peek() == Some(SyntaxKind::CARET) {
            self.bump();
            let rhs = self.parse_bitand()?;
            lhs ^= rhs;
        }
        Some(lhs)
    }

    fn parse_bitand(&mut self) -> Option<u64> {
        let mut lhs = self.parse_eq()?;
        while self.peek() == Some(SyntaxKind::AMP) {
            self.bump();
            let rhs = self.parse_eq()?;
            lhs &= rhs;
        }
        Some(lhs)
    }

    fn parse_eq(&mut self) -> Option<u64> {
        let mut lhs = self.parse_rel()?;
        loop {
            match self.peek() {
                Some(SyntaxKind::EQ_EQ | SyntaxKind::EQ_EQ_EQ) => {
                    self.bump();
                    let rhs = self.parse_rel()?;
                    lhs = u64::from(lhs == rhs);
                }
                Some(SyntaxKind::BANG_EQ | SyntaxKind::BANG_EQ_EQ) => {
                    self.bump();
                    let rhs = self.parse_rel()?;
                    lhs = u64::from(lhs != rhs);
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_rel(&mut self) -> Option<u64> {
        let mut lhs = self.parse_shift()?;
        loop {
            match self.peek() {
                Some(SyntaxKind::LT) => {
                    self.bump();
                    let rhs = self.parse_shift()?;
                    lhs = u64::from(lhs < rhs);
                }
                Some(SyntaxKind::LT_EQ) => {
                    self.bump();
                    let rhs = self.parse_shift()?;
                    lhs = u64::from(lhs <= rhs);
                }
                Some(SyntaxKind::GT) => {
                    self.bump();
                    let rhs = self.parse_shift()?;
                    lhs = u64::from(lhs > rhs);
                }
                Some(SyntaxKind::GT_EQ) => {
                    self.bump();
                    let rhs = self.parse_shift()?;
                    lhs = u64::from(lhs >= rhs);
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_shift(&mut self) -> Option<u64> {
        let mut lhs = self.parse_add()?;
        loop {
            match self.peek() {
                Some(SyntaxKind::LT_LT | SyntaxKind::LT_LT_LT) => {
                    self.bump();
                    let rhs = self.parse_add()?;
                    lhs = if rhs >= 64 {
                        0
                    } else {
                        lhs.wrapping_shl(rhs as u32)
                    };
                }
                Some(SyntaxKind::GT_GT | SyntaxKind::GT_GT_GT) => {
                    self.bump();
                    let rhs = self.parse_add()?;
                    lhs = if rhs >= 64 {
                        0
                    } else {
                        lhs.wrapping_shr(rhs as u32)
                    };
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_add(&mut self) -> Option<u64> {
        let mut lhs = self.parse_mul()?;
        loop {
            match self.peek() {
                Some(SyntaxKind::PLUS) => {
                    self.bump();
                    let rhs = self.parse_mul()?;
                    lhs = lhs.wrapping_add(rhs);
                }
                Some(SyntaxKind::MINUS) => {
                    self.bump();
                    let rhs = self.parse_mul()?;
                    lhs = lhs.wrapping_sub(rhs);
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<u64> {
        let mut lhs = self.parse_pow()?;
        loop {
            match self.peek() {
                Some(SyntaxKind::STAR) => {
                    self.bump();
                    let rhs = self.parse_pow()?;
                    lhs = lhs.wrapping_mul(rhs);
                }
                Some(SyntaxKind::SLASH) => {
                    self.bump();
                    let rhs = self.parse_pow()?;
                    if rhs == 0 {
                        return None;
                    }
                    lhs /= rhs;
                }
                Some(SyntaxKind::PERCENT) => {
                    self.bump();
                    let rhs = self.parse_pow()?;
                    if rhs == 0 {
                        return None;
                    }
                    lhs %= rhs;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_pow(&mut self) -> Option<u64> {
        let mut lhs = self.parse_unary()?;
        while self.peek() == Some(SyntaxKind::STAR_STAR) {
            self.bump();
            let rhs = self.parse_unary()?;
            lhs = if rhs == 0 {
                1
            } else if lhs == 0 {
                0
            } else if lhs == 1 {
                1
            } else if rhs > 63 {
                return None;
            } else {
                lhs.checked_pow(rhs as u32)?
            };
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<u64> {
        match self.peek() {
            Some(SyntaxKind::PLUS) => {
                self.bump();
                self.parse_unary()
            }
            Some(SyntaxKind::MINUS) => {
                self.bump();
                Some(self.parse_unary()?.wrapping_neg())
            }
            Some(SyntaxKind::TILDE) => {
                self.bump();
                Some(!self.parse_unary()?)
            }
            Some(SyntaxKind::BANG) => {
                self.bump();
                Some(u64::from(self.parse_unary()? == 0))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_cast_operand(&mut self, width_bits: Option<u64>, signed_cast: bool) -> Option<u64> {
        // Expect `'(expr)`
        if self.peek() != Some(SyntaxKind::APOSTROPHE)
            || self.peek_at(1) != Some(SyntaxKind::L_PAREN)
        {
            return None;
        }
        self.bump();
        self.bump();
        let val = self.parse_ternary()?;
        if self.peek() != Some(SyntaxKind::R_PAREN) {
            return None;
        }
        self.bump();
        match width_bits {
            Some(0) => None,
            Some(w) if signed_cast && w < 64 => {
                let masked = mask_to_width(val, w);
                let sign_bit = 1u64 << (w - 1);
                if masked & sign_bit != 0 {
                    Some(masked | !((1u64 << w) - 1))
                } else {
                    Some(masked)
                }
            }
            Some(w) => Some(mask_to_width(val, w)),
            None => Some(val),
        }
    }

    fn parse_primary(&mut self) -> Option<u64> {
        let tok = self.bump()?;
        match tok.kind {
            SyntaxKind::L_PAREN => {
                let val = self.parse_ternary()?;
                if self.peek() != Some(SyntaxKind::R_PAREN) {
                    return None;
                }
                self.bump();
                Some(val)
            }
            SyntaxKind::SYSTEM_IDENT => {
                let name = tok.text(self.source);
                if name == "$clog2" && self.peek() == Some(SyntaxKind::L_PAREN) {
                    self.bump();
                    let arg = self.parse_ternary()?;
                    if self.peek() != Some(SyntaxKind::R_PAREN) {
                        return None;
                    }
                    self.bump();
                    return Some(sv_clog2(arg));
                }
                None
            }
            SyntaxKind::INT_LITERAL
            | SyntaxKind::BASED_LITERAL
            | SyntaxKind::UNBASED_UNSIZED_LITERAL => {
                let text = tok.text(self.source);
                // Width cast: `8'(expr)`
                if tok.kind == SyntaxKind::INT_LITERAL
                    && self.peek() == Some(SyntaxKind::APOSTROPHE)
                    && self.peek_at(1) == Some(SyntaxKind::L_PAREN)
                {
                    let width = parse_sv_number_literal(text)?;
                    return self.parse_cast_operand(Some(width), false);
                }
                // Sized based literal tokenized as `INT_LITERAL` + `BASED_LITERAL` (`2'd5` -> `1`).
                if tok.kind == SyntaxKind::INT_LITERAL
                    && self.peek() == Some(SyntaxKind::BASED_LITERAL)
                {
                    let width = parse_sv_number_literal(text)?;
                    if width == 0 {
                        return None;
                    }
                    let base_tok = self.bump()?;
                    let raw_val = parse_sv_number_literal(base_tok.text(self.source))?;
                    return Some(mask_to_width(raw_val, width));
                }
                parse_sv_number_literal(text)
            }
            SyntaxKind::BIT_KW | SyntaxKind::LOGIC_KW | SyntaxKind::REG_KW => {
                self.parse_cast_operand(Some(1), false)
            }
            SyntaxKind::BYTE_KW => self.parse_cast_operand(Some(8), true),
            SyntaxKind::SHORTINT_KW => self.parse_cast_operand(Some(16), true),
            SyntaxKind::INT_KW | SyntaxKind::INTEGER_KW => self.parse_cast_operand(Some(32), true),
            SyntaxKind::LONGINT_KW => self.parse_cast_operand(Some(64), true),
            SyntaxKind::SIGNED_KW | SyntaxKind::UNSIGNED_KW => self.parse_cast_operand(None, false),
            SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT => {
                let name = clean_text(tok.text(self.source));
                if self.peek() == Some(SyntaxKind::COLON_COLON) {
                    self.bump();
                    let rhs = self.bump()?;
                    if !matches!(rhs.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
                        return None;
                    }
                    let sym = clean_text(rhs.text(self.source));
                    if self.peek() == Some(SyntaxKind::APOSTROPHE)
                        && self.peek_at(1) == Some(SyntaxKind::L_PAREN)
                    {
                        let width = self.pkg_env.get(&(name, sym)).copied();
                        return self.parse_cast_operand(width, false);
                    }
                    return self.pkg_env.get(&(name, sym)).copied();
                }
                if self.peek() == Some(SyntaxKind::APOSTROPHE)
                    && self.peek_at(1) == Some(SyntaxKind::L_PAREN)
                {
                    let width = self.env.get(&name).copied();
                    return self.parse_cast_operand(width, false);
                }
                self.env.get(&name).copied()
            }
            _ => None,
        }
    }
}

fn mask_to_width(val: u64, width: u64) -> u64 {
    if width >= 64 {
        val
    } else {
        val & ((1u64 << width) - 1)
    }
}

fn sv_clog2(val: u64) -> u64 {
    if val <= 1 {
        0
    } else {
        u64::from(64 - (val - 1).leading_zeros())
    }
}

fn parse_sv_number_literal(raw: &str) -> Option<u64> {
    let clean: String = raw.trim().chars().filter(|&ch| ch != '_').collect();
    if clean == "'0" {
        return Some(0);
    }
    if clean == "'1" {
        // Unbased unsized `'1` fills all bits with 1 depending on context width.
        return None;
    }
    if let Some((size_str, rest)) = clean.split_once('\'') {
        let width = if size_str.is_empty() {
            None
        } else {
            let w = size_str.parse::<u64>().ok()?;
            if w == 0 {
                return None;
            }
            Some(w)
        };
        let rest = rest
            .strip_prefix('s')
            .or_else(|| rest.strip_prefix('S'))
            .unwrap_or(rest);
        let mut chars = rest.chars();
        let base_ch = chars.next()?;
        let digits = chars.as_str();
        let raw_val = match base_ch.to_ascii_lowercase() {
            'd' => digits.parse::<u64>().ok()?,
            'h' => u64::from_str_radix(digits, 16).ok()?,
            'b' => u64::from_str_radix(digits, 2).ok()?,
            'o' => u64::from_str_radix(digits, 8).ok()?,
            _ => return None,
        };
        return Some(match width {
            Some(w) => mask_to_width(raw_val, w),
            None => raw_val,
        });
    }
    if let Some(hex) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        return u64::from_str_radix(hex, 16).ok();
    }
    clean.parse::<u64>().ok()
}
