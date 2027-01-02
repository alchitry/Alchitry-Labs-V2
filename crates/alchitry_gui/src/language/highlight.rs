use std::{ops::Range as ByteRange, rc::Rc};

use gpui_kit::{
    HighlightStyle, SharedString,
    base::input::{
        EditorState, FoldRange, InputEdit, InputHighlighter, InputHighlighterFactory, Rope,
    },
    *,
};

use super::folding::{
    LucidFoldTracker, acf_fold_ranges, lucid_fold_ranges, python_fold_ranges, sv_fold_ranges,
    tcl_fold_ranges,
};

#[derive(Clone)]
pub(super) struct AlchitryHighlighter {
    pub(super) language: SharedString,
    pub(super) source: String,
    pub(super) tokens: Vec<(ByteRange<usize>, &'static str)>,
    pub(super) cached_folds: Option<Vec<FoldRange>>,
}

pub(crate) fn highlighter_factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        matches!(
            language,
            "lucid" | "verilog" | "systemverilog" | "sv" | "acf" | "xdc" | "pcf" | "sdc" | "python"
        )
        .then(|| {
            Box::new(AlchitryHighlighter {
                language: SharedString::from(language),
                source: String::new(),
                tokens: Vec::new(),
                cached_folds: None,
            }) as Box<dyn InputHighlighter>
        })
    })
}

pub(crate) fn highlight_code_block(
    language: &str,
    code: &str,
) -> Vec<(ByteRange<usize>, HighlightStyle)> {
    let normalized = language.trim().to_ascii_lowercase();
    let tokens = tokens_for_language(normalized.as_str(), code);
    styles_from_tokens(&tokens, &(0..code.len()), code.len())
}

pub(crate) fn highlight_code_block_with_palette(
    language: &str,
    code: &str,
    palette: crate::theme::SyntaxPalette,
) -> Vec<(ByteRange<usize>, HighlightStyle)> {
    let normalized = language.trim().to_ascii_lowercase();
    let tokens = tokens_for_language(normalized.as_str(), code);
    tokens
        .into_iter()
        .filter(|(range, _)| range.start < range.end && range.end <= code.len())
        .map(|(range, kind)| (range, palette.style(kind)))
        .collect()
}

fn tokens_for_language(language: &str, source: &str) -> Vec<(ByteRange<usize>, &'static str)> {
    match language {
        "lucid" => lucid_tokens(source),
        "acf" => acf_tokens(source),
        "xdc" => xdc_tokens(source),
        "pcf" => pcf_tokens(source),
        "sdc" => sdc_tokens(source),
        "verilog" | "systemverilog" | "sv" => sv_tokens(source),
        "python" | "py" => generic_tokens(source, true),
        _ => Vec::new(),
    }
}

pub(super) fn sv_tokens(source: &str) -> Vec<(ByteRange<usize>, &'static str)> {
    alchitry_project::sv_highlight_tokens(source)
        .into_iter()
        .map(|token| (token.range, token.capture))
        .collect()
}

fn styles_from_tokens(
    tokens: &[(ByteRange<usize>, &'static str)],
    range: &ByteRange<usize>,
    source_len: usize,
) -> Vec<(ByteRange<usize>, HighlightStyle)> {
    let start = range.start.min(source_len);
    let end = range.end.min(source_len).max(start);
    let mut styles = Vec::new();
    let mut cursor = start;
    let first = tokens.partition_point(|(token, _)| token.end <= start);
    for (token, kind) in tokens[first..]
        .iter()
        .take_while(|(token, _)| token.start < end)
    {
        let token_start = token.start.max(start);
        let token_end = token.end.min(end);
        if cursor < token_start {
            styles.push((cursor..token_start, HighlightStyle::default()));
        }
        if token_start < token_end {
            styles.push((token_start..token_end, highlight_style(kind)));
            cursor = token_end;
        }
    }
    if cursor < end {
        styles.push((cursor..end, HighlightStyle::default()));
    }
    if styles.is_empty() && start < end {
        styles.push((start..end, HighlightStyle::default()));
    }
    styles
}

fn rope_matches_str(rope: &Rope, expected: &str) -> bool {
    if rope.len() != expected.len() {
        return false;
    }
    let mut offset = 0usize;
    let bytes = expected.as_bytes();
    for chunk in rope.chunks() {
        let chunk_bytes = chunk.as_bytes();
        let end = offset + chunk_bytes.len();
        if end > bytes.len() || &bytes[offset..end] != chunk_bytes {
            return false;
        }
        offset = end;
    }
    offset == bytes.len()
}

fn lucid_tokens_and_folds_fast(
    text: &str,
) -> (Vec<(ByteRange<usize>, &'static str)>, Vec<FoldRange>) {
    let mut offset = 0usize;
    let lexed = lucid_syntax::lex(text);
    let mut tokens = Vec::with_capacity(lexed.len() / 2);
    let mut fold_tracker = LucidFoldTracker::new();
    for token in lexed {
        let start = offset;
        offset += u32::from(token.len) as usize;
        if start < offset {
            fold_tracker.feed(token.kind, &text[start..offset]);
            if let Some(kind) = lucid_regular_token_kind(token.kind) {
                tokens.push((start..offset, kind));
            }
        }
    }
    (tokens, fold_tracker.finish())
}

impl InputHighlighter for AlchitryHighlighter {
    fn language(&self) -> SharedString {
        self.language.clone()
    }

    fn update(
        &mut self,
        _: Option<InputEdit>,
        text: &Rope,
        _: bool,
        _: &mut Window,
        _: &mut Context<EditorState>,
    ) {
        self.source = text.to_string();
        if self.language.as_ref() == "lucid"
            && !self.source.contains("hls")
            && !self.source.contains("#[")
        {
            let (tokens, folds) = lucid_tokens_and_folds_fast(&self.source);
            self.tokens = tokens;
            self.cached_folds = Some(folds);
        } else {
            self.tokens = tokens_for_language(self.language.as_ref(), &self.source);
            self.cached_folds = None;
        }
    }

    fn styles(
        &self,
        range: &ByteRange<usize>,
        _: &dyn gpui_kit::base::input::HighlightStyleResolver,
    ) -> Vec<(ByteRange<usize>, HighlightStyle)> {
        styles_from_tokens(&self.tokens, range, self.source.len())
    }

    fn fold_ranges(&self, text: &Rope) -> Vec<FoldRange> {
        let matches_source = rope_matches_str(text, &self.source);
        if matches_source && let Some(cached) = &self.cached_folds {
            return cached.clone();
        }
        let owned;
        let source = if matches_source {
            self.source.as_str()
        } else {
            owned = text.to_string();
            owned.as_str()
        };
        match self.language.as_ref() {
            "lucid" => lucid_fold_ranges(source),
            "acf" => acf_fold_ranges(source),
            "xdc" | "sdc" => tcl_fold_ranges(source),
            "verilog" | "systemverilog" | "sv" => sv_fold_ranges(source),
            "python" => python_fold_ranges(source),
            _ => Vec::new(),
        }
    }
}

fn highlight_style(kind: &str) -> HighlightStyle {
    crate::theme::syntax_style(kind)
}

fn lucid_regular_token_kind(kind: lucid_syntax::SyntaxKind) -> Option<&'static str> {
    use lucid_syntax::SyntaxKind as Kind;
    match kind {
        Kind::GLOBAL_KW | Kind::MODULE_KW | Kind::TESTBENCH_KW | Kind::HLS_KW => Some("module"),
        Kind::INPUT_KW
        | Kind::OUTPUT_KW
        | Kind::INOUT_KW
        | Kind::SIG_KW
        | Kind::VAR_KW
        | Kind::MEM_KW
        | Kind::STREAM_KW
        | Kind::DFF_KW
        | Kind::CONST_KW
        | Kind::ENUM_KW
        | Kind::STRUCT_KW => Some("declaration"),
        Kind::SIGNED_KW
        | Kind::FIXED_KW
        | Kind::FLOAT32_KW
        | Kind::FLOAT16_KW
        | Kind::BFLOAT16_KW => Some("signed"),
        Kind::FUN_KW
        | Kind::TEST_KW
        | Kind::ALWAYS_KW
        | Kind::IF_KW
        | Kind::ELSE_KW
        | Kind::CASE_KW
        | Kind::REPEAT_KW
        | Kind::WHILE_KW
        | Kind::FOR_KW
        | Kind::PAR_KW
        | Kind::PIPELINE_KW => Some("keyword"),
        Kind::DEFAULT_KW => Some("default_keyword"),
        Kind::STRING => Some("string"),
        Kind::HEX | Kind::BIN | Kind::DEC | Kind::INT => Some("number"),
        Kind::REAL => Some("real"),
        Kind::COMMENT | Kind::BLOCK_COMMENT => Some("comment"),
        Kind::FUNCTION_ID => Some("function"),
        Kind::CONST_ID => Some("constant"),
        Kind::SPACE_ID => Some("namespace"),
        Kind::SEMICOLON => Some("punctuation"),
        Kind::HASH
        | Kind::HASH_PAREN
        | Kind::HASH_BRACKET
        | Kind::ARROW
        | Kind::DOT
        | Kind::COMMA
        | Kind::L_PAREN
        | Kind::R_PAREN
        | Kind::L_BRACKET
        | Kind::R_BRACKET
        | Kind::L_BRACE
        | Kind::R_BRACE
        | Kind::LT
        | Kind::GT
        | Kind::C_OPEN
        | Kind::X_OPEN
        | Kind::COLON
        | Kind::EQ
        | Kind::TILDE
        | Kind::BANG
        | Kind::MINUS
        | Kind::PLUS
        | Kind::STAR
        | Kind::SLASH
        | Kind::SHR
        | Kind::SHL
        | Kind::SHR_ARITH
        | Kind::SHL_ARITH
        | Kind::AMP
        | Kind::CARET
        | Kind::PIPE
        | Kind::AND_AND
        | Kind::OR_OR
        | Kind::EQ_EQ
        | Kind::NOT_EQ
        | Kind::GE
        | Kind::LE
        | Kind::QUESTION => Some("operator"),
        _ => None,
    }
}

pub(super) fn lucid_tokens(text: &str) -> Vec<(ByteRange<usize>, &'static str)> {
    // Fast path: standard RTL Lucid without attributes (`#[`) or `hls` modules
    // needs zero CST parsing because every non-HLS keyword and literal is
    // already classified directly by `lucid_syntax::lex`.
    if !text.contains("hls") && !text.contains("#[") {
        let mut offset = 0usize;
        let lexed = lucid_syntax::lex(text);
        let mut tokens = Vec::with_capacity(lexed.len() / 2);
        for token in lexed {
            let start = offset;
            offset += u32::from(token.len) as usize;
            if start < offset
                && let Some(kind) = lucid_regular_token_kind(token.kind)
            {
                tokens.push((start..offset, kind));
            }
        }
        return tokens;
    }

    use lucid_syntax::{SyntaxElement, SyntaxKind as Kind, SyntaxNode};

    fn walk_lucid_node(
        node: &SyntaxNode,
        parent_kind: Option<Kind>,
        attr_depth: usize,
        tokens: &mut Vec<(ByteRange<usize>, &'static str)>,
    ) {
        let node_kind = node.kind();
        let next_attr_depth = attr_depth + usize::from(node_kind == Kind::ATTRIBUTE);
        for element in node.children_with_tokens() {
            match element {
                SyntaxElement::Node(child) => {
                    walk_lucid_node(&child, Some(node_kind), next_attr_depth, tokens);
                }
                SyntaxElement::Token(token) => {
                    let range = token.text_range();
                    let start = usize::from(range.start());
                    let end = usize::from(range.end());
                    if start >= end {
                        continue;
                    }
                    let in_attribute = next_attr_depth > 0;
                    let is_attr_or_arg_name = in_attribute
                        && node_kind == Kind::NAME
                        && matches!(parent_kind, Some(Kind::ATTRIBUTE | Kind::ATTR_ARG));
                    let kind = if is_attr_or_arg_name {
                        Some("annotation")
                    } else if in_attribute {
                        match token.kind() {
                            Kind::WHITESPACE | Kind::NEWLINE => None,
                            Kind::STRING => Some("string"),
                            Kind::HEX | Kind::BIN | Kind::DEC | Kind::INT => Some("number"),
                            Kind::REAL => Some("real"),
                            Kind::COMMENT | Kind::BLOCK_COMMENT => Some("comment"),
                            Kind::FUNCTION_ID => Some("function"),
                            Kind::CONST_ID => Some("constant"),
                            Kind::SPACE_ID => Some("namespace"),
                            _ => Some("annotation"),
                        }
                    } else if token.kind() == Kind::PIPELINE_KW && node_kind == Kind::HLS_MODULE {
                        Some("module")
                    } else {
                        lucid_regular_token_kind(token.kind())
                    };
                    if let Some(kind) = kind {
                        tokens.push((start..end, kind));
                    }
                }
            }
        }
    }

    let parsed = lucid_syntax::parse(text);
    let mut tokens = Vec::new();
    walk_lucid_node(&parsed.syntax_node(), None, 0, &mut tokens);
    tokens
}

pub(super) fn acf_tokens(text: &str) -> Vec<(ByteRange<usize>, &'static str)> {
    use acf_syntax::SyntaxKind as Kind;
    let mut offset = 0;
    acf_syntax::lex(text)
        .into_iter()
        .filter_map(|token| {
            let start = offset;
            offset += u32::from(token.len) as usize;
            let lexeme = &text[start..offset];
            let kind = match token.kind {
                Kind::PIN_KW | Kind::CLOCK_GROUP_KW => Some("declaration"),
                Kind::UNTIMED_KW => Some("keyword"),
                Kind::NATIVE_BLOCK | Kind::STRING => Some("string"),
                Kind::FREQ_UNIT | Kind::INT => Some("number"),
                Kind::REAL => Some("real"),
                Kind::COMMENT | Kind::BLOCK_COMMENT => Some("comment"),
                Kind::BASIC_NAME => match lexeme {
                    "SIDE" | "PINOUT" | "PULL" | "STANDARD" | "DRIVE" | "SLEW" | "FREQUENCY"
                    | "DIFF_TERM" | "INPUT_DELAY" | "OUTPUT_DELAY" => Some("keyword"),
                    "TOP"
                    | "BOTTOM"
                    | "V1"
                    | "V2"
                    | "PT_ALPHA"
                    | "UP"
                    | "DOWN"
                    | "KEEP"
                    | "FAST"
                    | "SLOW"
                    | "TRUE"
                    | "FALSE"
                    | "async"
                    | "exclusive"
                    | "physically_exclusive"
                    | "rise"
                    | "fall" => Some("constant"),
                    _ => None,
                },
                Kind::DOT
                | Kind::COMMA
                | Kind::SEMICOLON
                | Kind::EQ
                | Kind::MINUS
                | Kind::PLUS
                | Kind::L_PAREN
                | Kind::R_PAREN
                | Kind::L_BRACKET
                | Kind::R_BRACKET
                | Kind::L_BRACE
                | Kind::R_BRACE => Some("operator"),
                _ => None,
            }?;
            (start < offset).then_some((start..offset, kind))
        })
        .collect()
}

pub(super) fn xdc_tokens(text: &str) -> Vec<(ByteRange<usize>, &'static str)> {
    tcl_constraint_tokens(text, TclConstraintDialect::Xdc)
}

pub(super) fn sdc_tokens(text: &str) -> Vec<(ByteRange<usize>, &'static str)> {
    tcl_constraint_tokens(text, TclConstraintDialect::Sdc)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TclConstraintDialect {
    Xdc,
    Sdc,
}

fn tcl_constraint_tokens(
    text: &str,
    dialect: TclConstraintDialect,
) -> Vec<(ByteRange<usize>, &'static str)> {
    let mut tokens = Vec::new();
    let mut offset = 0;
    while offset < text.len() {
        let rest = &text[offset..];
        let character = rest.chars().next().expect("offset is a character boundary");
        if character.is_whitespace() {
            offset += character.len_utf8();
            continue;
        }
        let start = offset;
        let kind = if character == '#' {
            offset = rest
                .find(['\n', '\r'])
                .map_or(text.len(), |end| start + end);
            Some("comment")
        } else if character == '"' {
            offset += 1;
            let mut escaped = false;
            while offset < text.len() {
                let next = text[offset..]
                    .chars()
                    .next()
                    .expect("offset is a character boundary");
                offset += next.len_utf8();
                if escaped {
                    escaped = false;
                } else if next == '\\' {
                    escaped = true;
                } else if next == '"' {
                    break;
                }
            }
            Some("string")
        } else if character == '$' {
            offset += 1;
            if text[offset..].starts_with('{') {
                offset += 1;
                while offset < text.len() {
                    let next = text[offset..]
                        .chars()
                        .next()
                        .expect("offset is a character boundary");
                    offset += next.len_utf8();
                    if next == '}' {
                        break;
                    }
                }
            } else {
                while offset < text.len() {
                    let next = text[offset..]
                        .chars()
                        .next()
                        .expect("offset is a character boundary");
                    if next.is_ascii_alphanumeric() || matches!(next, '_' | ':') {
                        offset += next.len_utf8();
                    } else {
                        break;
                    }
                }
            }
            Some("namespace")
        } else if character == '-'
            && rest[1..]
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphabetic())
        {
            offset += 1;
            while offset < text.len() {
                let next = text[offset..]
                    .chars()
                    .next()
                    .expect("offset is a character boundary");
                if next.is_ascii_alphanumeric() || matches!(next, '_' | '-') {
                    offset += next.len_utf8();
                } else {
                    break;
                }
            }
            Some("declaration")
        } else if is_number_start(rest) {
            let (end, is_real) = scan_number(text, start);
            offset = end;
            Some(if is_real { "real" } else { "number" })
        } else if character.is_ascii_alphabetic() || character == '_' {
            offset += character.len_utf8();
            while offset < text.len() {
                let next = text[offset..]
                    .chars()
                    .next()
                    .expect("offset is a character boundary");
                if next.is_ascii_alphanumeric() || next == '_' {
                    offset += next.len_utf8();
                } else if next == '.'
                    && dialect == TclConstraintDialect::Xdc
                    && text[offset + 1..]
                        .chars()
                        .next()
                        .is_some_and(|ch| ch.is_ascii_uppercase())
                    && text[start..offset].bytes().all(|b| {
                        b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.')
                    })
                {
                    offset += 1;
                } else {
                    break;
                }
            }
            let word = &text[start..offset];
            classify_tcl_constraint_word(word, dialect)
        } else if character == ';' {
            offset += 1;
            Some("punctuation")
        } else if matches!(
            character,
            '[' | ']'
                | '{'
                | '}'
                | '('
                | ')'
                | '\\'
                | '*'
                | '/'
                | '+'
                | '-'
                | '='
                | '!'
                | '<'
                | '>'
                | '&'
                | '|'
        ) {
            offset += 1;
            Some("operator")
        } else {
            offset += character.len_utf8();
            None
        };
        if start < offset
            && let Some(kind) = kind
        {
            tokens.push((start..offset, kind));
        }
    }
    tokens
}

pub(super) fn pcf_tokens(text: &str) -> Vec<(ByteRange<usize>, &'static str)> {
    let mut tokens = Vec::new();
    let mut offset = 0;
    while offset < text.len() {
        let rest = &text[offset..];
        let character = rest.chars().next().expect("offset is a character boundary");
        if character.is_whitespace() {
            offset += character.len_utf8();
            continue;
        }
        let start = offset;
        let kind = if character == '#' {
            offset = rest
                .find(['\n', '\r'])
                .map_or(text.len(), |end| start + end);
            Some("comment")
        } else if character == '"' {
            offset += 1;
            let mut escaped = false;
            while offset < text.len() {
                let next = text[offset..]
                    .chars()
                    .next()
                    .expect("offset is a character boundary");
                offset += next.len_utf8();
                if escaped {
                    escaped = false;
                } else if next == '\\' {
                    escaped = true;
                } else if next == '"' {
                    break;
                }
            }
            Some("string")
        } else if character == '-'
            && rest[1..]
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '-')
        {
            offset += 1;
            while offset < text.len() {
                let next = text[offset..]
                    .chars()
                    .next()
                    .expect("offset is a character boundary");
                if next.is_ascii_alphanumeric() || matches!(next, '_' | '-') {
                    offset += next.len_utf8();
                } else {
                    break;
                }
            }
            Some("declaration")
        } else if character.is_ascii_digit() {
            offset += 1;
            while offset < text.len() {
                let next = text[offset..]
                    .chars()
                    .next()
                    .expect("offset is a character boundary");
                if next.is_ascii_alphanumeric() || matches!(next, '_' | '.') {
                    offset += next.len_utf8();
                } else {
                    break;
                }
            }
            let word = &text[start..offset];
            if word.bytes().all(|b| b.is_ascii_digit()) {
                Some("number")
            } else if word.contains('.') && word.parse::<f64>().is_ok() {
                Some("real")
            } else {
                None
            }
        } else if character.is_ascii_alphabetic() || character == '_' {
            offset += character.len_utf8();
            while offset < text.len() {
                let next = text[offset..]
                    .chars()
                    .next()
                    .expect("offset is a character boundary");
                if next.is_ascii_alphanumeric() || next == '_' {
                    offset += next.len_utf8();
                } else {
                    break;
                }
            }
            let word = &text[start..offset];
            if is_pcf_command(word) {
                Some("keyword")
            } else if is_pcf_constant(word) {
                Some("constant")
            } else {
                None
            }
        } else if character == ';' {
            offset += 1;
            Some("punctuation")
        } else if matches!(character, '[' | ']' | '{' | '}' | '(' | ')' | ',' | '\\') {
            offset += 1;
            Some("operator")
        } else {
            offset += character.len_utf8();
            None
        };
        if start < offset
            && let Some(kind) = kind
        {
            tokens.push((start..offset, kind));
        }
    }
    tokens
}

fn is_number_start(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if bytes[0].is_ascii_digit() {
        return true;
    }
    if bytes[0] == b'-' {
        return bytes.get(1).is_some_and(u8::is_ascii_digit)
            || (bytes.get(1) == Some(&b'.') && bytes.get(2).is_some_and(u8::is_ascii_digit));
    }
    bytes[0] == b'.' && bytes.get(1).is_some_and(u8::is_ascii_digit)
}

fn scan_number(text: &str, start: usize) -> (usize, bool) {
    let bytes = text.as_bytes();
    let mut offset = start;
    if bytes.get(offset) == Some(&b'-') {
        offset += 1;
    }
    if bytes.get(offset) == Some(&b'0') && matches!(bytes.get(offset + 1), Some(b'x' | b'X')) {
        offset += 2;
        while bytes.get(offset).is_some_and(u8::is_ascii_hexdigit) {
            offset += 1;
        }
        return (offset, false);
    }
    let mut is_real = false;
    while bytes.get(offset).is_some_and(u8::is_ascii_digit) {
        offset += 1;
    }
    if bytes.get(offset) == Some(&b'.') && bytes.get(offset + 1).is_some_and(u8::is_ascii_digit) {
        is_real = true;
        offset += 1;
        while bytes.get(offset).is_some_and(u8::is_ascii_digit) {
            offset += 1;
        }
    }
    if matches!(bytes.get(offset), Some(b'e' | b'E')) {
        let mut exp = offset + 1;
        if matches!(bytes.get(exp), Some(b'+' | b'-')) {
            exp += 1;
        }
        if bytes.get(exp).is_some_and(u8::is_ascii_digit) {
            is_real = true;
            offset = exp;
            while bytes.get(offset).is_some_and(u8::is_ascii_digit) {
                offset += 1;
            }
        }
    }
    (offset, is_real)
}

fn classify_tcl_constraint_word(word: &str, dialect: TclConstraintDialect) -> Option<&'static str> {
    if is_common_constraint_command(word)
        || is_tcl_keyword(word)
        || match dialect {
            TclConstraintDialect::Xdc => is_xdc_command(word),
            TclConstraintDialect::Sdc => is_sdc_command(word),
        }
    {
        return Some("keyword");
    }
    if is_common_constraint_query(word)
        || match dialect {
            TclConstraintDialect::Xdc => is_xdc_query(word),
            TclConstraintDialect::Sdc => is_sdc_query(word),
        }
    {
        return Some("function");
    }
    if dialect == TclConstraintDialect::Xdc && is_xdc_property(word) {
        return Some("type");
    }
    if is_constraint_constant(word) {
        return Some("constant");
    }
    None
}

fn is_tcl_keyword(word: &str) -> bool {
    matches!(
        word,
        "set"
            | "unset"
            | "if"
            | "else"
            | "elseif"
            | "for"
            | "foreach"
            | "while"
            | "switch"
            | "proc"
            | "return"
            | "expr"
            | "list"
            | "lindex"
            | "llength"
            | "lappend"
            | "concat"
            | "split"
            | "join"
            | "string"
            | "regexp"
            | "regsub"
            | "format"
            | "puts"
            | "source"
            | "incr"
            | "append"
            | "dict"
            | "array"
            | "global"
            | "variable"
            | "namespace"
            | "eval"
            | "uplevel"
            | "upvar"
            | "catch"
            | "error"
            | "break"
            | "continue"
    )
}

fn is_common_constraint_command(word: &str) -> bool {
    matches!(
        word,
        "create_clock"
            | "create_generated_clock"
            | "set_clock_groups"
            | "set_clock_latency"
            | "set_clock_uncertainty"
            | "set_clock_transition"
            | "set_clock_sense"
            | "set_propagated_clock"
            | "set_input_delay"
            | "set_output_delay"
            | "set_input_transition"
            | "set_false_path"
            | "set_multicycle_path"
            | "set_max_delay"
            | "set_min_delay"
            | "set_disable_timing"
            | "set_case_analysis"
            | "set_load"
            | "set_max_fanout"
            | "set_max_transition"
            | "set_max_capacitance"
            | "set_min_capacitance"
            | "set_max_time_borrow"
            | "set_data_check"
            | "set_units"
            | "set_hierarchy_separator"
            | "group_path"
    )
}

fn is_xdc_command(word: &str) -> bool {
    matches!(
        word,
        "set_property"
            | "reset_property"
            | "create_pblock"
            | "add_cells_to_pblock"
            | "remove_cells_from_pblock"
            | "resize_pblock"
            | "delete_pblocks"
            | "create_macro"
            | "update_macro"
            | "delete_macros"
            | "create_debug_core"
            | "create_debug_port"
            | "connect_debug_port"
            | "set_external_delay"
            | "set_bus_skew"
            | "set_max_skew"
            | "set_system_jitter"
            | "set_input_jitter"
            | "set_operating_conditions"
            | "config_timing_corners"
            | "create_waiver"
    )
}

fn is_sdc_command(word: &str) -> bool {
    matches!(
        word,
        "set_driving_cell"
            | "set_drive"
            | "set_max_area"
            | "set_wire_load_model"
            | "set_wire_load_mode"
            | "set_operating_conditions"
            | "set_ideal_network"
            | "set_dont_touch"
            | "set_dont_use"
            | "define_clock"
            | "define_attribute"
            | "define_global_attribute"
            | "define_io_standard"
            | "define_false_path"
            | "define_multicycle_path"
            | "define_reg_input_delay"
            | "define_reg_output_delay"
            | "define_input_delay"
            | "define_output_delay"
            | "define_clock_delay"
            | "define_scope_collection"
            | "define_current_design"
    )
}

fn is_common_constraint_query(word: &str) -> bool {
    matches!(
        word,
        "get_ports"
            | "get_pins"
            | "get_nets"
            | "get_cells"
            | "get_clocks"
            | "all_inputs"
            | "all_outputs"
            | "all_registers"
            | "all_clocks"
            | "all_fanin"
            | "all_fanout"
            | "current_design"
            | "current_instance"
    )
}

fn is_xdc_query(word: &str) -> bool {
    matches!(
        word,
        "get_property"
            | "get_bels"
            | "get_sites"
            | "get_tiles"
            | "get_nodes"
            | "get_pips"
            | "get_iobanks"
            | "get_package_pins"
            | "get_pblocks"
            | "get_clock_regions"
            | "get_slrs"
            | "get_debug_cores"
            | "get_debug_ports"
            | "get_ips"
            | "get_bd_cells"
            | "filter"
    )
}

fn is_sdc_query(word: &str) -> bool {
    matches!(
        word,
        "get_libs" | "get_lib_cells" | "get_lib_pins" | "get_designs" | "get_timing_paths"
    )
}

fn is_xdc_property(word: &str) -> bool {
    word.starts_with("BITSTREAM.")
        || word.starts_with("HD.")
        || word.starts_with("POST_CRC.")
        || word.starts_with("STARTUP.")
        || matches!(
            word,
            "PACKAGE_PIN"
                | "IOSTANDARD"
                | "LOC"
                | "BEL"
                | "SLEW"
                | "DRIVE"
                | "PULLUP"
                | "PULLDOWN"
                | "KEEPER"
                | "DIFF_TERM"
                | "DIFF_TERM_ADV"
                | "IN_TERM"
                | "OUT_TERM"
                | "IOB"
                | "ASYNC_REG"
                | "DONT_TOUCH"
                | "MARK_DEBUG"
                | "KEEP_HIERARCHY"
                | "MAX_FANOUT"
                | "RAM_STYLE"
                | "ROM_STYLE"
                | "USE_DSP"
                | "SHREG_EXTRACT"
                | "CLOCK_DEDICATED_ROUTE"
                | "CLOCK_BUFFER_TYPE"
                | "PROHIBIT"
                | "INTERNAL_VREF"
                | "CONFIG_VOLTAGE"
                | "CFGBVS"
                | "CONFIG_MODE"
                | "CONTAIN_ROUTING"
                | "EXCLUDE_PLACEMENT"
                | "IS_SOFT"
                | "FIXED_ROUTE"
                | "IS_ROUTE_FIXED"
                | "IS_BEL_FIXED"
                | "IS_LOC_FIXED"
                | "ROUTING_MODE"
        )
}

fn is_constraint_constant(word: &str) -> bool {
    matches!(
        word,
        "TRUE"
            | "FALSE"
            | "YES"
            | "NO"
            | "ON"
            | "OFF"
            | "FAST"
            | "SLOW"
            | "HIGH"
            | "LOW"
            | "NONE"
            | "VCCO"
            | "GND"
            | "LVCMOS33"
            | "LVCMOS25"
            | "LVCMOS18"
            | "LVCMOS15"
            | "LVCMOS12"
            | "LVTTL"
            | "LVDS"
            | "LVDS_25"
            | "TMDS_33"
            | "SSTL135"
            | "SSTL15"
            | "SSTL18_I"
            | "SSTL18_II"
            | "HSUL_12"
            | "HSTL_I"
            | "HSTL_II"
            | "HSTL_I_18"
            | "HSTL_II_18"
            | "DIFF_SSTL135"
            | "DIFF_SSTL15"
            | "DIFF_HSUL_12"
            | "DIFF_HSTL_I"
            | "DIFF_HSTL_II"
            | "DIFF_HSTL_I_18"
            | "DIFF_HSTL_II_18"
            | "MOBILE_DDR"
            | "PCI33_3"
            | "BLVDS_25"
            | "MINI_LVDS_25"
            | "PPDS_25"
            | "RSDS_25"
            | "SUB_LVDS"
            | "TML_33"
            | "BACKBONE"
            | "ANY_CMT_COLUMN"
            | "ANY_CMT_REGION"
            | "SPIx1"
            | "SPIx2"
            | "SPIx4"
            | "BPIx8"
            | "BPIx16"
            | "UNTUNED_SPLIT_40"
            | "UNTUNED_SPLIT_50"
            | "UNTUNED_SPLIT_60"
            | "BLOCK"
            | "DISTRIBUTED"
            | "AUTO"
            | "REGISTERS"
            | "ULTRA"
    )
}

fn is_pcf_command(word: &str) -> bool {
    matches!(
        word,
        "set_io"
            | "set_io_ff"
            | "set_location"
            | "set_frequency"
            | "set_io_bank"
            | "set_global_buf"
            | "set_glb_netwk"
    )
}

fn is_pcf_constant(word: &str) -> bool {
    matches!(
        word,
        "yes"
            | "no"
            | "true"
            | "false"
            | "on"
            | "off"
            | "YES"
            | "NO"
            | "TRUE"
            | "FALSE"
            | "ON"
            | "OFF"
            | "SB_LVCMOS"
            | "SB_LVDS_INPUT"
            | "SB_MDDR"
            | "SB_SUBLVDS_INPUT"
            | "SB_SSTL2_CLASS_2"
            | "SB_SSTL2_CLASS_1"
            | "SB_SSTL18_FULL"
            | "SB_SSTL18_HALF"
            | "SB_MDDR10"
            | "SB_MDDR8"
            | "SB_MDDR4"
            | "SB_MDDR2"
            | "LVCMOS33"
            | "LVCMOS25"
            | "LVCMOS18"
            | "LVCMOS15"
            | "LVCMOS12"
            | "LVTTL"
            | "LVDS"
    )
}

pub(super) fn generic_tokens(text: &str, python: bool) -> Vec<(ByteRange<usize>, &'static str)> {
    let mut tokens = Vec::new();
    let mut offset = 0;
    while offset < text.len() {
        let rest = &text[offset..];
        let character = rest.chars().next().expect("offset is a character boundary");
        if character.is_whitespace() {
            offset += character.len_utf8();
            continue;
        }
        let start = offset;
        let kind = if (python && character == '#') || (!python && rest.starts_with("//")) {
            offset = rest
                .find(['\n', '\r'])
                .map_or(text.len(), |end| start + end);
            Some("comment")
        } else if !python && rest.starts_with("/*") {
            offset = rest.find("*/").map_or(text.len(), |end| start + end + 2);
            Some("comment")
        } else if character == '"' || (python && character == '\'') {
            let quote = character;
            offset += character.len_utf8();
            let mut escaped = false;
            while offset < text.len() {
                let next = text[offset..]
                    .chars()
                    .next()
                    .expect("offset is a character boundary");
                offset += next.len_utf8();
                if escaped {
                    escaped = false;
                } else if next == '\\' {
                    escaped = true;
                } else if next == quote {
                    break;
                }
            }
            Some("string")
        } else if !python
            && character == '`'
            && rest[1..]
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        {
            offset += 1;
            while offset < text.len() {
                let next = text[offset..]
                    .chars()
                    .next()
                    .expect("offset is a character boundary");
                if next.is_ascii_alphanumeric() || next == '_' {
                    offset += next.len_utf8();
                } else {
                    break;
                }
            }
            Some("namespace")
        } else if character.is_ascii_digit()
            || (!python
                && character == '\''
                && rest[1..]
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_alphanumeric()))
        {
            offset += character.len_utf8();
            while offset < text.len() {
                let next = text[offset..]
                    .chars()
                    .next()
                    .expect("offset is a character boundary");
                if next.is_ascii_alphanumeric()
                    || matches!(next, '_' | '.')
                    || (!python && next == '\'')
                {
                    offset += next.len_utf8();
                } else {
                    break;
                }
            }
            Some("number")
        } else if character.is_ascii_alphabetic() || character == '_' || character == '$' {
            offset += character.len_utf8();
            while offset < text.len() {
                let next = text[offset..]
                    .chars()
                    .next()
                    .expect("offset is a character boundary");
                if next.is_ascii_alphanumeric() || next == '_' || (!python && next == '$') {
                    offset += next.len_utf8();
                } else {
                    break;
                }
            }
            let word = &text[start..offset];
            if (python && is_python_keyword(word)) || (!python && is_sv_keyword(word)) {
                Some("keyword")
            } else if !python && word.starts_with('$') {
                Some("function")
            } else if !python && word.chars().next().is_some_and(char::is_uppercase) {
                Some("type")
            } else {
                None
            }
        } else {
            offset += character.len_utf8();
            Some("operator")
        };
        if start < offset
            && let Some(kind) = kind
        {
            tokens.push((start..offset, kind));
        }
    }
    tokens
}

fn is_python_keyword(word: &str) -> bool {
    matches!(
        word,
        "and"
            | "as"
            | "assert"
            | "async"
            | "await"
            | "break"
            | "class"
            | "continue"
            | "def"
            | "del"
            | "elif"
            | "else"
            | "except"
            | "False"
            | "finally"
            | "for"
            | "from"
            | "global"
            | "if"
            | "import"
            | "in"
            | "is"
            | "lambda"
            | "None"
            | "nonlocal"
            | "not"
            | "or"
            | "pass"
            | "raise"
            | "return"
            | "True"
            | "try"
            | "while"
            | "with"
            | "yield"
    )
}

fn is_sv_keyword(word: &str) -> bool {
    matches!(
        word,
        "always"
            | "always_comb"
            | "always_ff"
            | "always_latch"
            | "assert"
            | "assign"
            | "automatic"
            | "begin"
            | "bit"
            | "break"
            | "byte"
            | "case"
            | "casex"
            | "casez"
            | "const"
            | "continue"
            | "default"
            | "disable"
            | "else"
            | "end"
            | "endcase"
            | "endfunction"
            | "endgenerate"
            | "endinterface"
            | "endmodule"
            | "endpackage"
            | "endtask"
            | "enum"
            | "event"
            | "export"
            | "for"
            | "forever"
            | "fork"
            | "function"
            | "generate"
            | "genvar"
            | "if"
            | "import"
            | "initial"
            | "inout"
            | "input"
            | "int"
            | "integer"
            | "interface"
            | "join"
            | "join_any"
            | "join_none"
            | "localparam"
            | "logic"
            | "longint"
            | "module"
            | "negedge"
            | "output"
            | "package"
            | "parameter"
            | "posedge"
            | "real"
            | "realtime"
            | "ref"
            | "reg"
            | "repeat"
            | "return"
            | "shortint"
            | "signed"
            | "static"
            | "string"
            | "struct"
            | "task"
            | "time"
            | "typedef"
            | "unsigned"
            | "void"
            | "wait"
            | "while"
            | "wire"
    )
}
