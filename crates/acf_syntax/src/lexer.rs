use logos::Logos;
use rowan::TextSize;

use crate::syntax_kind::SyntaxKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: SyntaxKind,
    pub len: TextSize,
}

#[derive(Clone, Copy, Debug, Logos, PartialEq, Eq)]
enum RawKind {
    #[regex(r"native[ \t\r\n]+\{", priority = 5)]
    NativeStart,
    #[regex(r"[mM]?[hH][zZ]|[kK][hH][zZ]|[gG][hH][zZ]", priority = 4)]
    FreqUnit,
    #[regex(r"[A-Za-z][A-Za-z0-9_]*")]
    Name,
    #[regex(r"[0-9]*\.[0-9]+|[0-9]+\.[0-9]*", priority = 3)]
    Real,
    #[regex(r"[0-9]+")]
    Int,
    #[regex(r#""(?:\\[^\r\n]|[^\\"\r\n])*""#)]
    String,
    #[regex(r"\r\n|\n|\r")]
    Newline,
    #[token("/*", priority = 5)]
    BlockCommentStart,
    #[regex(r"//[^\r\n]*", allow_greedy = true)]
    Comment,
    #[regex(r"[ \t]+")]
    Whitespace,
    #[token(";")]
    Semicolon,
    #[token(",")]
    Comma,
    #[token("(")]
    LParen,
    #[token(")")]
    RParen,
    #[token("{")]
    LBrace,
    #[token("}")]
    RBrace,
    #[token("[")]
    LBracket,
    #[token("]")]
    RBracket,
    #[token(".")]
    Dot,
    #[token("=")]
    Eq,
    #[token("-")]
    Minus,
    #[token("+")]
    Plus,
    #[regex(r"(?s:.)", priority = 0)]
    Other,
}

pub fn lex(text: &str) -> Vec<Token> {
    let mut result = Vec::new();
    let mut base = 0;

    while base < text.len() {
        let mut lexer = RawKind::lexer(&text[base..]);
        let mut restarted = false;
        while let Some(kind) = lexer.next() {
            let span = lexer.span();
            let start = base + span.start;
            let end = base + span.end;
            let kind = kind.unwrap_or(RawKind::Other);
            if kind == RawKind::NativeStart {
                let native_end = find_native_end(text, end);
                result.push(Token {
                    kind: SyntaxKind::NATIVE_BLOCK,
                    len: TextSize::from((native_end - start) as u32),
                });
                base = native_end;
                restarted = true;
                break;
            }
            if kind == RawKind::BlockCommentStart {
                if let Some(comment_end) = find_block_comment_end(text, start) {
                    result.push(Token {
                        kind: SyntaxKind::BLOCK_COMMENT,
                        len: TextSize::from((comment_end - start) as u32),
                    });
                    base = comment_end;
                } else {
                    result.push(Token {
                        kind: SyntaxKind::ERROR_TOKEN,
                        len: TextSize::from((end - start) as u32),
                    });
                    base = end;
                }
                restarted = true;
                break;
            }
            result.push(Token {
                kind: map_kind(kind, &text[start..end]),
                len: TextSize::from((end - start) as u32),
            });
        }
        if !restarted {
            break;
        }
    }

    result
}

fn find_block_comment_end(text: &str, start: usize) -> Option<usize> {
    text[start + 2..]
        .find("*/")
        .map(|offset| start + offset + 4)
}

fn find_native_end(text: &str, body_start: usize) -> usize {
    let mut depth = 1u32;
    for (offset, ch) in text[body_start..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return body_start + offset;
                }
            }
            _ => {}
        }
    }
    text.len()
}

fn map_kind(kind: RawKind, text: &str) -> SyntaxKind {
    match kind {
        RawKind::NativeStart => unreachable!(),
        RawKind::FreqUnit => SyntaxKind::FREQ_UNIT,
        RawKind::Name if text == "pin" => SyntaxKind::PIN_KW,
        RawKind::Name if text == "clock_group" => SyntaxKind::CLOCK_GROUP_KW,
        RawKind::Name if text == "UNTIMED" => SyntaxKind::UNTIMED_KW,
        RawKind::Name => SyntaxKind::BASIC_NAME,
        RawKind::Real => SyntaxKind::REAL,
        RawKind::Int => SyntaxKind::INT,
        RawKind::String => SyntaxKind::STRING,
        RawKind::Newline => SyntaxKind::NEWLINE,
        RawKind::BlockCommentStart => unreachable!(),
        RawKind::Comment => SyntaxKind::COMMENT,
        RawKind::Whitespace => SyntaxKind::WHITESPACE,
        RawKind::Semicolon => SyntaxKind::SEMICOLON,
        RawKind::Comma => SyntaxKind::COMMA,
        RawKind::LParen => SyntaxKind::L_PAREN,
        RawKind::RParen => SyntaxKind::R_PAREN,
        RawKind::LBrace => SyntaxKind::L_BRACE,
        RawKind::RBrace => SyntaxKind::R_BRACE,
        RawKind::LBracket => SyntaxKind::L_BRACKET,
        RawKind::RBracket => SyntaxKind::R_BRACKET,
        RawKind::Dot => SyntaxKind::DOT,
        RawKind::Eq => SyntaxKind::EQ,
        RawKind::Minus => SyntaxKind::MINUS,
        RawKind::Plus => SyntaxKind::PLUS,
        RawKind::Other => SyntaxKind::ERROR_TOKEN,
    }
}
