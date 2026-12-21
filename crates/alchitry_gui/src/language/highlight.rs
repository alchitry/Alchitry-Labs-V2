use std::{ops::Range as ByteRange, rc::Rc};

use gpui_kit::{
    HighlightStyle, SharedString,
    base::input::{
        EditorState, FoldRange, InputEdit, InputHighlighter, InputHighlighterFactory, Rope,
    },
    *,
};

use super::folding::{acf_fold_ranges, lucid_fold_ranges, python_fold_ranges, sv_fold_ranges};

#[derive(Clone)]
pub(super) struct AlchitryHighlighter {
    pub(super) language: SharedString,
    pub(super) source: String,
    pub(super) tokens: Vec<(ByteRange<usize>, &'static str)>,
}

pub(crate) fn highlighter_factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        matches!(
            language,
            "lucid" | "verilog" | "systemverilog" | "acf" | "python"
        )
        .then(|| {
            Box::new(AlchitryHighlighter {
                language: SharedString::from(language),
                source: String::new(),
                tokens: Vec::new(),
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

fn tokens_for_language(language: &str, source: &str) -> Vec<(ByteRange<usize>, &'static str)> {
    match language {
        "lucid" => lucid_tokens(source),
        "acf" => acf_tokens(source),
        "verilog" | "systemverilog" | "sv" => generic_tokens(source, false),
        "python" | "py" => generic_tokens(source, true),
        _ => Vec::new(),
    }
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
        self.tokens = tokens_for_language(self.language.as_ref(), &self.source);
    }

    fn styles(
        &self,
        range: &ByteRange<usize>,
        _: &dyn gpui_kit::base::input::HighlightStyleResolver,
    ) -> Vec<(ByteRange<usize>, HighlightStyle)> {
        styles_from_tokens(&self.tokens, range, self.source.len())
    }

    fn fold_ranges(&self, text: &Rope) -> Vec<FoldRange> {
        let source = text.to_string();
        match self.language.as_ref() {
            "lucid" => lucid_fold_ranges(&source),
            "acf" => acf_fold_ranges(&source),
            "verilog" | "systemverilog" => sv_fold_ranges(&source),
            "python" => python_fold_ranges(&source),
            _ => Vec::new(),
        }
    }
}

fn highlight_style(kind: &str) -> HighlightStyle {
    crate::theme::syntax_style(kind)
}

pub(super) fn lucid_tokens(text: &str) -> Vec<(ByteRange<usize>, &'static str)> {
    use lucid_syntax::SyntaxKind as Kind;
    let mut offset = 0;
    lucid_syntax::lex(text)
        .into_iter()
        .filter_map(|token| {
            let start = offset;
            offset += u32::from(token.len) as usize;
            let kind = match token.kind {
                Kind::GLOBAL_KW | Kind::MODULE_KW | Kind::TESTBENCH_KW => Some("module"),
                Kind::INPUT_KW
                | Kind::OUTPUT_KW
                | Kind::INOUT_KW
                | Kind::SIG_KW
                | Kind::DFF_KW
                | Kind::CONST_KW
                | Kind::ENUM_KW
                | Kind::STRUCT_KW => Some("declaration"),
                Kind::SIGNED_KW => Some("signed"),
                Kind::FUN_KW
                | Kind::TEST_KW
                | Kind::ALWAYS_KW
                | Kind::IF_KW
                | Kind::ELSE_KW
                | Kind::CASE_KW
                | Kind::REPEAT_KW => Some("keyword"),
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
            }?;
            (start < offset).then_some((start..offset, kind))
        })
        .collect()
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
                Kind::PIN_KW => Some("declaration"),
                Kind::NATIVE_BLOCK => Some("string"),
                Kind::FREQ_UNIT | Kind::INT => Some("number"),
                Kind::REAL => Some("real"),
                Kind::COMMENT | Kind::BLOCK_COMMENT => Some("comment"),
                Kind::BASIC_NAME => match lexeme {
                    "SIDE" | "PINOUT" | "PULL" | "STANDARD" | "DRIVE" | "SLEW" | "FREQUENCY"
                    | "DIFF_TERM" => Some("keyword"),
                    "TOP" | "BOTTOM" | "V1" | "V2" | "PT_ALPHA" | "UP" | "DOWN" | "KEEP"
                    | "FAST" | "SLOW" | "TRUE" | "FALSE" => Some("constant"),
                    _ => None,
                },
                Kind::DOT
                | Kind::COMMA
                | Kind::SEMICOLON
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
        } else if matches!(character, '\'' | '"') {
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
        } else if character.is_ascii_digit() {
            offset += character.len_utf8();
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
            | "assign"
            | "begin"
            | "case"
            | "casex"
            | "casez"
            | "default"
            | "else"
            | "end"
            | "endcase"
            | "endfunction"
            | "endmodule"
            | "endpackage"
            | "function"
            | "if"
            | "inout"
            | "input"
            | "integer"
            | "logic"
            | "localparam"
            | "module"
            | "output"
            | "package"
            | "parameter"
            | "reg"
            | "signed"
            | "struct"
            | "typedef"
            | "unsigned"
            | "wire"
    )
}
