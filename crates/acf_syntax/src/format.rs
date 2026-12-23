use crate::{SyntaxKind as K, lex, parse};

pub fn format(text: &str) -> String {
    if !parse(text).errors().is_empty() {
        return text.to_owned();
    }
    let tokens = lex(text);
    let mut offsets = Vec::with_capacity(tokens.len() + 1);
    let mut offset = 0usize;
    offsets.push(offset);
    for token in &tokens {
        offset += u32::from(token.len) as usize;
        offsets.push(offset);
    }

    let mut output = String::new();
    let mut depth = 0usize;
    let mut line_start = true;
    for (index, token) in tokens.iter().enumerate() {
        if token.kind == K::SEMICOLON
            && next_significant(&tokens, index).is_none_or(|next| next == K::NEWLINE)
        {
            continue;
        }
        let source = &text[offsets[index]..offsets[index + 1]];
        match token.kind {
            K::WHITESPACE => {
                if !line_start && !output.ends_with([' ', '\n']) {
                    output.push(' ');
                }
            }
            K::NEWLINE => {
                while output.ends_with(' ') {
                    output.pop();
                }
                if !output.is_empty() && !output.ends_with('\n') {
                    output.push('\n');
                }
                line_start = true;
            }
            K::R_BRACE => {
                depth = depth.saturating_sub(1);
                if line_start {
                    output.push_str(&"    ".repeat(depth));
                    line_start = false;
                }
                output.push_str(source);
            }
            K::L_BRACE => {
                if line_start {
                    output.push_str(&"    ".repeat(depth));
                    line_start = false;
                }
                output.push_str(source);
                depth += 1;
            }
            _ => {
                if line_start {
                    output.push_str(&"    ".repeat(depth));
                    line_start = false;
                }
                output.push_str(&source.replace("\r\n", "\n").replace('\r', "\n"));
                if token.kind == K::NATIVE_BLOCK {
                    depth += 1;
                    if source.contains('\n') {
                        line_start = source.ends_with('\n');
                    }
                }
            }
        }
    }
    while output.ends_with([' ', '\n']) {
        output.pop();
    }
    if !output.is_empty() {
        output.push('\n');
    }
    output
}

fn next_significant(tokens: &[crate::Token], index: usize) -> Option<K> {
    tokens[index + 1..]
        .iter()
        .find(|token| !token.kind.is_trivia())
        .map(|token| token.kind)
}
