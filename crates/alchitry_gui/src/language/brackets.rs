use std::ops::Range as ByteRange;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BracketKind {
    Paren,
    Bracket,
    Brace,
    Angle,
    BeginEnd,
    CaseEndcase,
    ForkJoin,
    GenerateEndgenerate,
}

#[derive(Clone)]
struct BracketToken {
    range: ByteRange<usize>,
    kind: BracketKind,
    open: bool,
}

fn collect_brackets(language: &str, text: &str) -> Vec<BracketToken> {
    match language {
        "lucid" => {
            use lucid_syntax::{SyntaxElement, SyntaxKind as Kind};
            let parsed = lucid_syntax::parse(text);
            let root = parsed.syntax_node();
            let mut out = Vec::new();
            for element in root.descendants_with_tokens() {
                match element {
                    SyntaxElement::Token(token) => {
                        let range = token.text_range();
                        let start = usize::from(range.start());
                        let end = usize::from(range.end());
                        match token.kind() {
                            Kind::L_PAREN => out.push(BracketToken {
                                range: start..end,
                                kind: BracketKind::Paren,
                                open: true,
                            }),
                            Kind::HASH_PAREN if end > start => out.push(BracketToken {
                                range: (end - 1)..end,
                                kind: BracketKind::Paren,
                                open: true,
                            }),
                            Kind::R_PAREN => out.push(BracketToken {
                                range: start..end,
                                kind: BracketKind::Paren,
                                open: false,
                            }),
                            Kind::L_BRACKET => out.push(BracketToken {
                                range: start..end,
                                kind: BracketKind::Bracket,
                                open: true,
                            }),
                            Kind::HASH_BRACKET if end > start => out.push(BracketToken {
                                range: (end - 1)..end,
                                kind: BracketKind::Bracket,
                                open: true,
                            }),
                            Kind::R_BRACKET => out.push(BracketToken {
                                range: start..end,
                                kind: BracketKind::Bracket,
                                open: false,
                            }),
                            Kind::L_BRACE | Kind::C_OPEN | Kind::X_OPEN => out.push(BracketToken {
                                range: start..end,
                                kind: BracketKind::Brace,
                                open: true,
                            }),
                            Kind::R_BRACE => out.push(BracketToken {
                                range: start..end,
                                kind: BracketKind::Brace,
                                open: false,
                            }),
                            _ => {}
                        }
                    }
                    SyntaxElement::Node(node) if node.kind() == Kind::STRUCT_TYPE => {
                        for child in node.children_with_tokens() {
                            let SyntaxElement::Token(token) = child else {
                                continue;
                            };
                            let range = token.text_range();
                            let start = usize::from(range.start());
                            let end = usize::from(range.end());
                            match token.kind() {
                                Kind::LT => out.push(BracketToken {
                                    range: start..end,
                                    kind: BracketKind::Angle,
                                    open: true,
                                }),
                                Kind::GT => out.push(BracketToken {
                                    range: start..end,
                                    kind: BracketKind::Angle,
                                    open: false,
                                }),
                                _ => {}
                            }
                        }
                    }
                    SyntaxElement::Node(_) => {}
                }
            }
            out.sort_by_key(|token| (token.range.start, token.range.end));
            out
        }
        "acf" => {
            use acf_syntax::SyntaxKind as Kind;
            let mut offset = 0;
            let mut out = Vec::new();
            for token in acf_syntax::lex(text) {
                let len = u32::from(token.len) as usize;
                let start = offset;
                offset += len;
                match token.kind {
                    Kind::L_PAREN => out.push(BracketToken {
                        range: start..offset,
                        kind: BracketKind::Paren,
                        open: true,
                    }),
                    Kind::R_PAREN => out.push(BracketToken {
                        range: start..offset,
                        kind: BracketKind::Paren,
                        open: false,
                    }),
                    Kind::L_BRACKET => out.push(BracketToken {
                        range: start..offset,
                        kind: BracketKind::Bracket,
                        open: true,
                    }),
                    Kind::R_BRACKET => out.push(BracketToken {
                        range: start..offset,
                        kind: BracketKind::Bracket,
                        open: false,
                    }),
                    Kind::L_BRACE => out.push(BracketToken {
                        range: start..offset,
                        kind: BracketKind::Brace,
                        open: true,
                    }),
                    Kind::R_BRACE => out.push(BracketToken {
                        range: start..offset,
                        kind: BracketKind::Brace,
                        open: false,
                    }),
                    _ => {}
                }
            }
            out
        }
        "verilog" | "systemverilog" | "sv" => alchitry_project::sv_bracket_tokens(text)
            .into_iter()
            .map(|token| BracketToken {
                range: token.range,
                kind: match token.kind {
                    alchitry_project::SvBracketKind::Paren => BracketKind::Paren,
                    alchitry_project::SvBracketKind::Bracket => BracketKind::Bracket,
                    alchitry_project::SvBracketKind::Brace => BracketKind::Brace,
                    alchitry_project::SvBracketKind::BeginEnd => BracketKind::BeginEnd,
                    alchitry_project::SvBracketKind::CaseEndcase => BracketKind::CaseEndcase,
                    alchitry_project::SvBracketKind::ForkJoin => BracketKind::ForkJoin,
                    alchitry_project::SvBracketKind::GenerateEndgenerate => {
                        BracketKind::GenerateEndgenerate
                    }
                },
                open: token.open,
            })
            .collect(),
        _ => collect_generic_brackets(
            text,
            matches!(language, "python" | "xdc" | "pcf" | "sdc"),
            language == "python",
        ),
    }
}

fn collect_generic_brackets(
    text: &str,
    hash_comments: bool,
    single_quoted_strings: bool,
) -> Vec<BracketToken> {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut out = Vec::new();
    while index < bytes.len() {
        if hash_comments && bytes[index] == b'#' {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if !hash_comments && bytes[index..].starts_with(b"//") {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if !hash_comments && bytes[index..].starts_with(b"/*") {
            index += 2;
            while index < bytes.len() && !bytes[index..].starts_with(b"*/") {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }
        if bytes[index] == b'"' || (single_quoted_strings && bytes[index] == b'\'') {
            let quote = bytes[index];
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index = (index + 2).min(bytes.len());
                } else if bytes[index] == quote {
                    index += 1;
                    break;
                } else {
                    index += 1;
                }
            }
            continue;
        }
        let token = match bytes[index] {
            b'(' => Some((BracketKind::Paren, true)),
            b')' => Some((BracketKind::Paren, false)),
            b'[' => Some((BracketKind::Bracket, true)),
            b']' => Some((BracketKind::Bracket, false)),
            b'{' => Some((BracketKind::Brace, true)),
            b'}' => Some((BracketKind::Brace, false)),
            _ => None,
        };
        if let Some((kind, open)) = token {
            out.push(BracketToken {
                range: index..(index + 1),
                kind,
                open,
            });
        }
        index += 1;
    }
    out
}

fn is_bracket_byte(byte: u8, allow_angle: bool) -> bool {
    matches!(byte, b'(' | b')' | b'[' | b']' | b'{' | b'}')
        || (allow_angle && matches!(byte, b'<' | b'>'))
}

fn is_sv_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn cursor_touches_sv_block_keyword(text: &str, cursor: usize) -> bool {
    let bytes = text.as_bytes();
    let probe = if cursor < bytes.len() && is_sv_ident_byte(bytes[cursor]) {
        cursor
    } else if cursor > 0 && bytes.get(cursor - 1).is_some_and(|&b| is_sv_ident_byte(b)) {
        cursor - 1
    } else {
        return false;
    };
    let mut start = probe;
    while start > 0 && is_sv_ident_byte(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = probe + 1;
    while end < bytes.len() && is_sv_ident_byte(bytes[end]) {
        end += 1;
    }
    matches!(
        text.get(start..end),
        Some(
            "begin"
                | "end"
                | "case"
                | "casez"
                | "casex"
                | "randcase"
                | "endcase"
                | "fork"
                | "join"
                | "join_any"
                | "join_none"
                | "generate"
                | "endgenerate"
        )
    )
}

pub(crate) fn cursor_touches_bracket(language: &str, text: &str, cursor: usize) -> bool {
    let bytes = text.as_bytes();
    let allow_angle = language == "lucid";
    if cursor > 0
        && bytes
            .get(cursor - 1)
            .is_some_and(|&b| is_bracket_byte(b, allow_angle))
    {
        return true;
    }
    if bytes
        .get(cursor)
        .is_some_and(|&b| is_bracket_byte(b, allow_angle))
    {
        return true;
    }
    if allow_angle
        && bytes.get(cursor).is_some_and(|&b| matches!(b, b'c' | b'x'))
        && bytes.get(cursor + 1) == Some(&b'{')
    {
        return true;
    }
    if matches!(language, "verilog" | "systemverilog" | "sv")
        && cursor_touches_sv_block_keyword(text, cursor)
    {
        return true;
    }
    false
}

pub(crate) fn matching_bracket_pair(
    language: &str,
    text: &str,
    cursor: usize,
) -> Option<(ByteRange<usize>, ByteRange<usize>)> {
    if !cursor_touches_bracket(language, text, cursor) {
        return None;
    }
    let tokens = collect_brackets(language, text);
    if tokens.is_empty() {
        return None;
    }
    let mut stack: Vec<usize> = Vec::new();
    let mut pairs: Vec<Option<usize>> = vec![None; tokens.len()];
    for (index, token) in tokens.iter().enumerate() {
        if token.open {
            stack.push(index);
        } else if let Some(pos) = stack
            .iter()
            .rposition(|&open_idx| tokens[open_idx].kind == token.kind)
        {
            let open_idx = stack.remove(pos);
            pairs[open_idx] = Some(index);
            pairs[index] = Some(open_idx);
        }
    }

    // Multi-character openers such as `c{`/`x{` span two bytes, so a caret
    // landing inside the token still counts as touching the bracket.
    let left = tokens
        .iter()
        .position(|token| token.range.start < cursor && cursor <= token.range.end)
        .filter(|&index| pairs[index].is_some());
    let right = tokens
        .iter()
        .position(|token| token.range.start <= cursor && cursor < token.range.end)
        .filter(|&index| pairs[index].is_some());
    // Prefer the innermost pair: the right bracket only wins when both neighbours open a
    // group, e.g. `(|())`; otherwise the left one does, e.g. `(()|)` and `()|()`.
    let target_idx = match (left, right) {
        (Some(left), Some(right)) if tokens[left].open && tokens[right].open => right,
        (Some(left), _) => left,
        (None, Some(right)) => right,
        (None, None) => return None,
    };
    let partner_idx = pairs[target_idx]?;
    let (first, second) = if target_idx < partner_idx {
        (
            tokens[target_idx].range.clone(),
            tokens[partner_idx].range.clone(),
        )
    } else {
        (
            tokens[partner_idx].range.clone(),
            tokens[target_idx].range.clone(),
        )
    };
    Some((first, second))
}
