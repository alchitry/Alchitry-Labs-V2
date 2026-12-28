use std::collections::{HashMap, HashSet};

use crate::{SyntaxKind as K, SyntaxNode, SyntaxToken, lex, parse};

type ByteRange = (usize, usize);
type Spacing = HashMap<ByteRange, (Option<bool>, Option<bool>)>;

pub fn format(text: &str) -> String {
    let parsed = parse(text);
    if !parsed.errors().is_empty() {
        return text.to_owned();
    }

    let root = parsed.syntax_node();
    let tokens = lex(text);
    let mut line_starts = vec![0];
    for (offset, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            line_starts.push(offset + 1);
        }
    }
    let mut ranges = Vec::new();
    for node in root.descendants() {
        indentation_ranges(&node, &mut ranges, &line_starts);
    }
    let spacing = operator_spacing(&root);

    let mut token_ranges = Vec::with_capacity(tokens.len());
    let mut offset = 0;
    for token in &tokens {
        let end = offset + u32::from(token.len) as usize;
        token_ranges.push((offset, end));
        offset = end;
    }

    let mut indentation_by_line = HashMap::new();
    for (index, token) in tokens.iter().enumerate() {
        if token.kind.is_trivia() || token.kind == K::NEWLINE {
            continue;
        }
        let (start, end) = token_ranges[index];
        let line = line_at(&line_starts, start);
        let depth = ranges
            .iter()
            .filter(|(range_start, range_end)| *range_start <= start && end <= *range_end)
            .count();
        indentation_by_line.entry(line).or_insert(depth);
    }

    let mut pieces: Vec<String> = tokens
        .iter()
        .enumerate()
        .map(|(index, token)| {
            let (start, end) = token_ranges[index];
            let original = &text[start..end];
            match token.kind {
                K::NEWLINE => "\n".to_owned(),
                K::BLOCK_COMMENT => original.replace("\r\n", "\n").replace('\r', "\n"),
                K::SEMICOLON if adjacent_to_newline(&tokens, index) => String::new(),
                _ => original.to_owned(),
            }
        })
        .collect();
    let mut insert_space_before = vec![false; tokens.len()];
    normalize_spacing(
        &tokens,
        &token_ranges,
        &spacing,
        &mut pieces,
        &mut insert_space_before,
    );

    let mut rendered = String::new();
    for (index, piece) in pieces.into_iter().enumerate() {
        if insert_space_before[index] {
            rendered.push(' ');
        }
        rendered.push_str(&piece);
    }

    let (comment_lines, block_comment_lines) = comment_lines(&tokens, &token_ranges, &line_starts);
    apply_indentation(
        &rendered,
        &indentation_by_line,
        &comment_lines,
        &block_comment_lines,
    )
}

fn indentation_ranges(node: &SyntaxNode, ranges: &mut Vec<ByteRange>, line_starts: &[usize]) {
    match node.kind() {
        K::MODULE_BODY | K::HLS_BODY => push_excluding_ends(node, ranges),
        K::GLOBAL => push_between(node, K::L_BRACE, K::R_BRACE, ranges),
        K::ASSIGN_BLOCK | K::ENUM_DEC | K::STRUCT_DEC => {
            push_between(node, K::L_BRACE, K::R_BRACE, ranges)
        }
        K::PARAM_LIST => push_between(node, K::HASH_PAREN, K::R_PAREN, ranges),
        K::PORT_LIST
        | K::STRUCT_MEMBER_CONST
        | K::STRUCT_CONST
        | K::SIG_CON
        | K::PARAM_CON
        | K::INST_CONS
        | K::FUNCTION_CALL
        | K::CALL_EXPR
        | K::GROUP_EXPR
        | K::IF_STAT
        | K::REPEAT_STAT
        | K::WHILE_STAT
        | K::FOR_STAT => push_between(node, K::L_PAREN, K::R_PAREN, ranges),
        K::ATTRIBUTE => {
            push_between(node, K::HASH_BRACKET, K::R_BRACKET, ranges);
            push_between(node, K::L_PAREN, K::R_PAREN, ranges);
        }
        K::FIXED_TYPE => push_between(node, K::LT, K::GT, ranges),
        K::ARRAY_SIZE | K::ARRAY_INDEX => push_between(node, K::L_BRACKET, K::R_BRACKET, ranges),
        K::STRUCT_TYPE
        | K::BIT_SELECTOR_CONST
        | K::BIT_SELECTOR_FIX_WIDTH
        | K::CONCAT_EXPR
        | K::ARRAY_EXPR => push_excluding_ends(node, ranges),
        K::DUP_EXPR => push_between(node, K::X_OPEN, K::R_BRACE, ranges),
        K::CASE_STAT => {
            push_between(node, K::L_PAREN, K::R_PAREN, ranges);
            push_between(node, K::L_BRACE, K::R_BRACE, ranges);
        }
        K::CASE_BLOCK => push_including_ends(node, ranges),
        K::BLOCK => indent_block(node, ranges, line_starts),
        _ => {}
    }
}

fn push_between(node: &SyntaxNode, open: K, close: K, ranges: &mut Vec<ByteRange>) {
    let direct_tokens: Vec<_> = node
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .collect();
    let Some(open) = direct_tokens.iter().find(|token| token.kind() == open) else {
        return;
    };
    let Some(close) = direct_tokens
        .iter()
        .rev()
        .find(|token| token.kind() == close)
    else {
        return;
    };
    let start = u32::from(open.text_range().end()) as usize;
    let end = u32::from(close.text_range().start()) as usize;
    if start < end {
        ranges.push((start, end));
    }
}

fn push_excluding_ends(node: &SyntaxNode, ranges: &mut Vec<ByteRange>) {
    let Some((first, last)) = first_last_significant(node) else {
        return;
    };
    let start = u32::from(first.text_range().end()) as usize;
    let end = u32::from(last.text_range().start()) as usize;
    if start < end {
        ranges.push((start, end));
    }
}

fn push_including_ends(node: &SyntaxNode, ranges: &mut Vec<ByteRange>) {
    let Some((first, last)) = first_last_significant(node) else {
        return;
    };
    let start = u32::from(first.text_range().start()) as usize;
    let end = u32::from(last.text_range().end()) as usize;
    if start < end {
        ranges.push((start, end));
    }
}

fn first_last_significant(node: &SyntaxNode) -> Option<(SyntaxToken, SyntaxToken)> {
    let mut tokens = node
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| !token.kind().is_trivia() && token.kind() != K::NEWLINE);
    let first = tokens.next()?;
    let last = tokens.last().unwrap_or_else(|| first.clone());
    Some((first, last))
}

fn indent_block(node: &SyntaxNode, ranges: &mut Vec<ByteRange>, line_starts: &[usize]) {
    let Some((first, last)) = first_last_significant(node) else {
        return;
    };
    if first.kind() == K::L_BRACE {
        push_between(node, K::L_BRACE, K::R_BRACE, ranges);
        return;
    }

    let Some(parent) = node.parent() else {
        push_including_ends(node, ranges);
        return;
    };
    if parent.kind() == K::ELSE_STAT
        && first.kind() == K::IF_KW
        && let Some((parent_first, _)) = first_last_significant(&parent)
        && line_at(
            line_starts,
            u32::from(parent_first.text_range().start()) as usize,
        ) == line_at(line_starts, u32::from(first.text_range().start()) as usize)
    {
        return;
    }

    let start = u32::from(first.text_range().start()) as usize;
    let end = u32::from(last.text_range().end()) as usize;
    if start < end {
        ranges.push((start, end));
    }
}

fn operator_spacing(root: &SyntaxNode) -> Spacing {
    let mut spacing = HashMap::new();
    for node in root.descendants() {
        match node.kind() {
            K::BIN_EXPR => {
                for token in direct_tokens(&node) {
                    if is_binary_operator(token.kind()) {
                        mark_spacing(&mut spacing, &token, Some(true), Some(true));
                    }
                }
            }
            K::PREFIX_EXPR => {
                if let Some(token) = direct_tokens(&node)
                    .into_iter()
                    .find(|token| is_prefix_operator(token.kind()))
                {
                    mark_spacing(&mut spacing, &token, None, Some(false));
                }
            }
            K::TERNARY_EXPR => {
                for token in direct_tokens(&node) {
                    if matches!(token.kind(), K::QUESTION | K::COLON) {
                        mark_spacing(&mut spacing, &token, Some(true), Some(true));
                    }
                }
            }
            K::ATTRIBUTE => {
                for token in direct_tokens(&node) {
                    if token.kind() == K::ARROW {
                        mark_spacing(&mut spacing, &token, Some(true), Some(true));
                    }
                }
            }
            _ => {}
        }
    }
    spacing
}

fn direct_tokens(node: &SyntaxNode) -> Vec<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|element| element.into_token())
        .collect()
}

fn mark_spacing(
    spacing: &mut Spacing,
    token: &SyntaxToken,
    before: Option<bool>,
    after: Option<bool>,
) {
    let range = token.text_range();
    spacing.insert(
        (
            u32::from(range.start()) as usize,
            u32::from(range.end()) as usize,
        ),
        (before, after),
    );
}

fn is_binary_operator(kind: K) -> bool {
    matches!(
        kind,
        K::STAR
            | K::SLASH
            | K::PLUS
            | K::MINUS
            | K::SHR
            | K::SHL
            | K::SHR_ARITH
            | K::SHL_ARITH
            | K::AMP
            | K::CARET
            | K::PIPE
            | K::LT
            | K::GT
            | K::EQ_EQ
            | K::NOT_EQ
            | K::GE
            | K::LE
            | K::AND_AND
            | K::OR_OR
    )
}

fn is_prefix_operator(kind: K) -> bool {
    matches!(
        kind,
        K::TILDE | K::BANG | K::MINUS | K::PIPE | K::AMP | K::CARET
    )
}

fn tokens_would_merge(left: K, right: K) -> bool {
    matches!((left, right), (K::PIPE, K::PIPE) | (K::AMP, K::AMP))
}

fn spacing_between(
    tokens: &[crate::Token],
    token_ranges: &[ByteRange],
    left: usize,
    right: usize,
    spacing: &Spacing,
) -> Option<bool> {
    let left_token = tokens[left];
    let right_token = tokens[right];
    if left_token.kind.is_trivia()
        || right_token.kind.is_trivia()
        || left_token.kind == K::NEWLINE
        || right_token.kind == K::NEWLINE
    {
        return None;
    }
    if tokens_would_merge(left_token.kind, right_token.kind) {
        return Some(true);
    }
    if left_token.kind == K::EQ || right_token.kind == K::EQ {
        return Some(true);
    }
    let left_after = spacing
        .get(&token_ranges[left])
        .and_then(|(_, after)| *after);
    let right_before = spacing
        .get(&token_ranges[right])
        .and_then(|(before, _)| *before);
    if left_after == Some(true) || right_before == Some(true) {
        return Some(true);
    }
    if left_after == Some(false) || right_before == Some(false) {
        return Some(false);
    }
    if left_token.kind == K::COMMA {
        return Some(!matches!(
            right_token.kind,
            K::R_PAREN | K::R_BRACKET | K::R_BRACE
        ));
    }
    if right_token.kind == K::COMMA || right_token.kind == K::COLON {
        return Some(false);
    }
    if left_token.kind == K::COLON {
        return Some(true);
    }
    None
}

fn normalize_spacing(
    tokens: &[crate::Token],
    token_ranges: &[ByteRange],
    spacing: &Spacing,
    pieces: &mut [String],
    insert_space_before: &mut [bool],
) {
    let mut index = 0;
    while index < tokens.len() {
        if tokens[index].kind == K::WHITESPACE {
            let start = index;
            while index < tokens.len() && tokens[index].kind == K::WHITESPACE {
                index += 1;
            }
            let end = index;
            if let (Some(left), Some(right)) =
                (start.checked_sub(1), (end < tokens.len()).then_some(end))
                && let Some(space) = spacing_between(tokens, token_ranges, left, right, spacing)
            {
                pieces[start] = if space { " ".to_owned() } else { String::new() };
                for piece in pieces.iter_mut().take(end).skip(start + 1) {
                    piece.clear();
                }
            }
        } else {
            if index > 0
                && tokens[index - 1].kind != K::WHITESPACE
                && spacing_between(tokens, token_ranges, index - 1, index, spacing) == Some(true)
            {
                insert_space_before[index] = true;
            }
            index += 1;
        }
    }
}

fn adjacent_to_newline(tokens: &[crate::Token], index: usize) -> bool {
    let previous = (0..index)
        .rev()
        .find(|&at| !tokens[at].kind.is_trivia())
        .map(|at| tokens[at].kind);
    let next = (index + 1..tokens.len())
        .find(|&at| !tokens[at].kind.is_trivia())
        .map(|at| tokens[at].kind);
    previous == Some(K::NEWLINE) || next == Some(K::NEWLINE)
}

fn comment_lines(
    tokens: &[crate::Token],
    token_ranges: &[ByteRange],
    line_starts: &[usize],
) -> (HashSet<usize>, HashSet<usize>) {
    let mut comments = HashSet::new();
    let mut blocks = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if !matches!(token.kind, K::COMMENT | K::BLOCK_COMMENT) {
            continue;
        }
        let (start, end) = token_ranges[index];
        let first = line_at(line_starts, start);
        let last = line_at(line_starts, end.saturating_sub(1));
        comments.extend(first..=last);
        if token.kind == K::BLOCK_COMMENT {
            blocks.push((start, end));
        }
    }
    let mut inside_blocks = HashSet::new();
    for (line, start) in line_starts.iter().copied().enumerate().skip(1) {
        if blocks
            .iter()
            .any(|(block_start, block_end)| *block_start < start && start < *block_end)
        {
            inside_blocks.insert(line);
        }
    }
    (comments, inside_blocks)
}

fn apply_indentation(
    text: &str,
    indentation_by_line: &HashMap<usize, usize>,
    comment_lines: &HashSet<usize>,
    block_comment_lines: &HashSet<usize>,
) -> String {
    let mut output = String::new();
    for (line_number, line) in text.split_inclusive('\n').enumerate() {
        let has_newline = line.ends_with('\n');
        let body = line.strip_suffix('\n').unwrap_or(line);
        let trimmed_end = if comment_lines.contains(&line_number) {
            body
        } else {
            body.trim_end_matches([' ', '\t'])
        };
        if let Some(depth) = indentation_by_line.get(&line_number)
            && !block_comment_lines.contains(&line_number)
        {
            let content = trimmed_end.trim_start_matches([' ', '\t']);
            if !content.is_empty() {
                output.push_str(&" ".repeat(depth * 4));
                output.push_str(content);
            }
        } else {
            output.push_str(trimmed_end);
        }
        if has_newline {
            output.push('\n');
        }
    }
    output
}

fn line_at(line_starts: &[usize], offset: usize) -> usize {
    line_starts
        .partition_point(|start| *start <= offset)
        .saturating_sub(1)
}
