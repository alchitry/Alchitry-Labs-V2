use logos::Logos;
use rowan::TextSize;

use crate::syntax_kind::SyntaxKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: SyntaxKind,
    pub len: TextSize,
}

#[derive(Clone, Copy, Debug, Logos)]
enum RawKind {
    #[regex(r"[A-Za-z0-9_]+")]
    Word,
    #[regex(
        r"(?:[0-9][0-9_]*\.[0-9][0-9_]*|\.[0-9][0-9_]*|[0-9][0-9_]*\.)(?:[eE][+-]?[0-9][0-9_]*)?|[0-9][0-9_]*[eE][+-]?[0-9][0-9_]*",
        priority = 3
    )]
    Real,
    #[regex(r#""(?:\\[^\r\n]|[^\\"\r\n])*""#)]
    String,
    #[regex(r"\$[a-z][a-zA-Z0-9_]*")]
    FunctionId,
    #[regex(r"//[^\r\n]*", allow_greedy = true)]
    Comment,
    #[regex(r"[ \t]+")]
    Whitespace,
    #[regex(r"\r?\n")]
    Newline,
    #[token("#(")]
    HashParen,
    #[token("#[")]
    HashBracket,
    #[token("#")]
    Hash,
    #[token("->")]
    Arrow,
    #[token("c{")]
    COpen,
    #[token("x{")]
    XOpen,
    #[token("(")]
    LParen,
    #[token(")")]
    RParen,
    #[token("[")]
    LBracket,
    #[token("]")]
    RBracket,
    #[token("{")]
    LBrace,
    #[token("}")]
    RBrace,
    #[token("<<<")]
    ShlArith,
    #[token(">>>")]
    ShrArith,
    #[token("<<")]
    Shl,
    #[token(">>")]
    Shr,
    #[token("&&")]
    AndAnd,
    #[token("||")]
    OrOr,
    #[token("==")]
    EqEq,
    #[token("!=")]
    NotEq,
    #[token(">=")]
    Ge,
    #[token("<=")]
    Le,
    #[token("<")]
    Lt,
    #[token(">")]
    Gt,
    #[token(".")]
    Dot,
    #[token(",")]
    Comma,
    #[token(";")]
    Semicolon,
    #[token(":")]
    Colon,
    #[token("=")]
    Eq,
    #[token("~")]
    Tilde,
    #[token("!")]
    Bang,
    #[token("-")]
    Minus,
    #[token("+")]
    Plus,
    #[token("*")]
    Star,
    #[token("/")]
    Slash,
    #[token("&")]
    Amp,
    #[token("^")]
    Caret,
    #[token("|")]
    Pipe,
    #[token("?")]
    Question,
    #[regex(r"(?s:.)", priority = 0)]
    Other,
    BlockComment,
}

#[derive(Clone, Copy)]
struct RawToken {
    kind: RawKind,
    start: usize,
    end: usize,
}

const KEYWORDS: &[(&str, SyntaxKind)] = &[
    ("global", SyntaxKind::GLOBAL_KW),
    ("module", SyntaxKind::MODULE_KW),
    ("testbench", SyntaxKind::TESTBENCH_KW),
    ("input", SyntaxKind::INPUT_KW),
    ("output", SyntaxKind::OUTPUT_KW),
    ("inout", SyntaxKind::INOUT_KW),
    ("signed", SyntaxKind::SIGNED_KW),
    ("sig", SyntaxKind::SIG_KW),
    ("dff", SyntaxKind::DFF_KW),
    ("const", SyntaxKind::CONST_KW),
    ("enum", SyntaxKind::ENUM_KW),
    ("struct", SyntaxKind::STRUCT_KW),
    ("fun", SyntaxKind::FUN_KW),
    ("test", SyntaxKind::TEST_KW),
    ("always", SyntaxKind::ALWAYS_KW),
    ("if", SyntaxKind::IF_KW),
    ("else", SyntaxKind::ELSE_KW),
    ("case", SyntaxKind::CASE_KW),
    ("default", SyntaxKind::DEFAULT_KW),
    ("repeat", SyntaxKind::REPEAT_KW),
];

pub fn lex(text: &str) -> Vec<Token> {
    let mut raw = Vec::new();
    let mut lexer = RawKind::lexer(text);
    while let Some(kind) = lexer.next() {
        let span = lexer.span();
        let kind = kind.unwrap_or(RawKind::Other);
        if matches!(kind, RawKind::Slash)
            && let Some(body) = lexer.remainder().strip_prefix('*')
            && let Some(end) = body.find("*/")
        {
            let bump = 1 + end + 2;
            lexer.bump(bump);
            raw.push(RawToken {
                kind: RawKind::BlockComment,
                start: span.start,
                end: span.end + bump,
            });
            continue;
        }
        raw.push(RawToken {
            kind,
            start: span.start,
            end: span.end,
        });
    }
    let mut tokens = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        let token = raw[index];
        if matches!(token.kind, RawKind::Word) {
            let word = &text[token.start..token.end];
            if word.ends_with('x') && text[token.end..].starts_with('{') {
                emit_word(&word[..word.len() - 1], &mut tokens);
                tokens.push(make_token(SyntaxKind::X_OPEN, 2));
                index += 1;
                if raw.get(index).is_some_and(|next| {
                    matches!(next.kind, RawKind::LBrace) && next.start == token.end
                }) {
                    index += 1;
                }
                continue;
            }
            emit_word(word, &mut tokens);
        } else if matches!(token.kind, RawKind::Minus) && token.end - token.start > 1 {
            tokens.push(make_token(SyntaxKind::MINUS, 1));
            let mut suffix_end = token.end;
            let mut next_index = index + 1;
            while raw
                .get(next_index)
                .is_some_and(|next| matches!(next.kind, RawKind::Word) && next.start == suffix_end)
            {
                suffix_end = raw[next_index].end;
                next_index += 1;
            }
            if raw.get(next_index).is_some_and(|next| {
                matches!(next.kind, RawKind::LBrace) && next.start == suffix_end
            }) {
                suffix_end += 1;
                next_index += 1;
            }
            tokens.extend(lex(&text[token.start + 1..suffix_end]));
            index = next_index;
            continue;
        } else {
            tokens.push(make_token(map_raw(token.kind), token.end - token.start));
        }
        index += 1;
    }
    tokens
}

fn emit_word(word: &str, tokens: &mut Vec<Token>) {
    let mut remaining = word;
    while !remaining.is_empty() {
        let (kind, len) = best_word_match(remaining);
        tokens.push(make_token(kind, len));
        remaining = &remaining[len..];
    }
}

fn best_word_match(word: &str) -> (SyntaxKind, usize) {
    let mut best = (SyntaxKind::ERROR_TOKEN, 0, u8::MAX);
    for (keyword, kind) in KEYWORDS {
        if word.starts_with(keyword) {
            choose(&mut best, *kind, keyword.len(), 0);
        }
    }

    choose(
        &mut best,
        SyntaxKind::HEX,
        radix_len(word, b'h', Radix::Hex),
        1,
    );
    choose(
        &mut best,
        SyntaxKind::BIN,
        radix_len(word, b'b', Radix::Bin),
        2,
    );
    choose(
        &mut best,
        SyntaxKind::DEC,
        radix_len(word, b'd', Radix::Dec),
        3,
    );
    choose(&mut best, SyntaxKind::INT, digit_len(word), 4);
    choose(&mut best, SyntaxKind::TYPE_ID, type_id_len(word), 5);
    choose(&mut best, SyntaxKind::CONST_ID, const_id_len(word), 6);
    choose(&mut best, SyntaxKind::SPACE_ID, space_id_len(word), 7);

    if best.1 == 0 {
        (
            SyntaxKind::ERROR_TOKEN,
            word.chars().next().unwrap().len_utf8(),
        )
    } else {
        (best.0, best.1)
    }
}

fn choose(best: &mut (SyntaxKind, usize, u8), kind: SyntaxKind, len: usize, priority: u8) {
    if len > best.1 || (len == best.1 && len > 0 && priority < best.2) {
        *best = (kind, len, priority);
    }
}

#[derive(Clone, Copy)]
enum Radix {
    Hex,
    Bin,
    Dec,
}

fn radix_len(word: &str, marker: u8, radix: Radix) -> usize {
    let bytes = word.as_bytes();
    let mut marker_pos = if bytes
        .first()
        .is_some_and(|byte| (b'1'..=b'9').contains(byte))
    {
        let mut pos = 1;
        while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        pos
    } else {
        0
    };
    if bytes.get(marker_pos) == Some(&b's') {
        marker_pos += 1;
    }
    if bytes.get(marker_pos) != Some(&marker) {
        return 0;
    }
    let mut end = marker_pos + 1;
    let mut has_digit = false;
    while let Some(&byte) = bytes.get(end) {
        let valid = match radix {
            Radix::Hex => {
                byte.is_ascii_hexdigit() || matches!(byte, b'z' | b'Z' | b'X' | b'x' | b'_')
            }
            Radix::Bin => matches!(byte, b'0' | b'1' | b'z' | b'Z' | b'X' | b'x' | b'_'),
            Radix::Dec => byte.is_ascii_digit() || byte == b'_',
        };
        if !valid {
            break;
        }
        if byte != b'_' {
            has_digit = true;
        }
        end += 1;
    }
    if has_digit { end } else { 0 }
}

fn digit_len(word: &str) -> usize {
    word.bytes()
        .take_while(|byte| byte.is_ascii_digit() || *byte == b'_')
        .count()
}

fn type_id_len(word: &str) -> usize {
    let bytes = word.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_lowercase) {
        0
    } else {
        bytes.len()
    }
}

fn const_id_len(word: &str) -> usize {
    let bytes = word.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_uppercase) {
        return 0;
    }
    bytes
        .iter()
        .take_while(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || **byte == b'_')
        .count()
}

fn space_id_len(word: &str) -> usize {
    if word.as_bytes().first().is_some_and(u8::is_ascii_uppercase) {
        word.len()
    } else {
        0
    }
}

fn make_token(kind: SyntaxKind, len: usize) -> Token {
    Token {
        kind,
        len: TextSize::from(u32::try_from(len).expect("a token cannot exceed TextSize")),
    }
}

fn map_raw(kind: RawKind) -> SyntaxKind {
    match kind {
        RawKind::Word => unreachable!("word tokens are classified separately"),
        RawKind::Real => SyntaxKind::REAL,
        RawKind::String => SyntaxKind::STRING,
        RawKind::FunctionId => SyntaxKind::FUNCTION_ID,
        RawKind::Comment => SyntaxKind::COMMENT,
        RawKind::Whitespace => SyntaxKind::WHITESPACE,
        RawKind::Newline => SyntaxKind::NEWLINE,
        RawKind::HashParen => SyntaxKind::HASH_PAREN,
        RawKind::HashBracket => SyntaxKind::HASH_BRACKET,
        RawKind::Hash => SyntaxKind::HASH,
        RawKind::Arrow => SyntaxKind::ARROW,
        RawKind::COpen => SyntaxKind::C_OPEN,
        RawKind::XOpen => SyntaxKind::X_OPEN,
        RawKind::LParen => SyntaxKind::L_PAREN,
        RawKind::RParen => SyntaxKind::R_PAREN,
        RawKind::LBracket => SyntaxKind::L_BRACKET,
        RawKind::RBracket => SyntaxKind::R_BRACKET,
        RawKind::LBrace => SyntaxKind::L_BRACE,
        RawKind::RBrace => SyntaxKind::R_BRACE,
        RawKind::Shl => SyntaxKind::SHL,
        RawKind::Shr => SyntaxKind::SHR,
        RawKind::ShlArith => SyntaxKind::SHL_ARITH,
        RawKind::ShrArith => SyntaxKind::SHR_ARITH,
        RawKind::AndAnd => SyntaxKind::AND_AND,
        RawKind::OrOr => SyntaxKind::OR_OR,
        RawKind::EqEq => SyntaxKind::EQ_EQ,
        RawKind::NotEq => SyntaxKind::NOT_EQ,
        RawKind::Ge => SyntaxKind::GE,
        RawKind::Le => SyntaxKind::LE,
        RawKind::Lt => SyntaxKind::LT,
        RawKind::Gt => SyntaxKind::GT,
        RawKind::Dot => SyntaxKind::DOT,
        RawKind::Comma => SyntaxKind::COMMA,
        RawKind::Semicolon => SyntaxKind::SEMICOLON,
        RawKind::Colon => SyntaxKind::COLON,
        RawKind::Eq => SyntaxKind::EQ,
        RawKind::Tilde => SyntaxKind::TILDE,
        RawKind::Bang => SyntaxKind::BANG,
        RawKind::Minus => SyntaxKind::MINUS,
        RawKind::Plus => SyntaxKind::PLUS,
        RawKind::Star => SyntaxKind::STAR,
        RawKind::Slash => SyntaxKind::SLASH,
        RawKind::Amp => SyntaxKind::AMP,
        RawKind::Caret => SyntaxKind::CARET,
        RawKind::Pipe => SyntaxKind::PIPE,
        RawKind::Question => SyntaxKind::QUESTION,
        RawKind::Other => SyntaxKind::ERROR_TOKEN,
        RawKind::BlockComment => SyntaxKind::BLOCK_COMMENT,
    }
}
