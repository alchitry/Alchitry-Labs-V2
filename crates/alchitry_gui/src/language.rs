#[path = "theme.rs"]
pub(super) mod theme;

use std::{ops::Range as ByteRange, path::Path, rc::Rc};

use alchitry_diagnostics::{FileId, LineIndex};
use alchitry_project::{WorkspaceCompletion, WorkspaceHover};
use gpui_kit::{
    HighlightStyle, SharedString,
    base::input::{
        CompletionProvider, DefinitionProvider, EditorState, FoldRange, HoverProvider, InputEdit,
        InputHighlighter, InputHighlighterFactory, Rope, ShowDocumentHandler,
    },
    *,
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, Hover,
    HoverContents, LocationLink, MarkupContent, MarkupKind, Position, Range, Uri,
};
use text_size::{TextRange, TextSize};
use url::Url;

use super::workspace::{SharedWorkspace, WorkspaceShell};

#[derive(Clone)]
pub(super) struct WorkspaceLanguageProvider {
    shared: SharedWorkspace,
    file: FileId,
    generation: u64,
}

#[derive(Clone)]
struct AlchitryHighlighter {
    language: SharedString,
    source: String,
    tokens: Vec<(ByteRange<usize>, &'static str)>,
}

pub(super) fn highlighter_factory() -> InputHighlighterFactory {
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
        self.tokens = match self.language.as_ref() {
            "lucid" => lucid_tokens(&self.source),
            "acf" => acf_tokens(&self.source),
            "verilog" | "systemverilog" => generic_tokens(&self.source, false),
            "python" => generic_tokens(&self.source, true),
            _ => Vec::new(),
        };
    }

    fn styles(
        &self,
        range: &ByteRange<usize>,
        _: &dyn gpui_kit::base::input::HighlightStyleResolver,
    ) -> Vec<(ByteRange<usize>, HighlightStyle)> {
        let start = range.start.min(self.source.len());
        let end = range.end.min(self.source.len()).max(start);
        let mut styles = Vec::new();
        let mut cursor = start;
        for (token, kind) in self
            .tokens
            .iter()
            .filter(|(token, _)| token.end > start && token.start < end)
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

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

fn highlight_style(kind: &str) -> HighlightStyle {
    theme::syntax_style(kind)
}

fn lucid_tokens(text: &str) -> Vec<(ByteRange<usize>, &'static str)> {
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

fn acf_tokens(text: &str) -> Vec<(ByteRange<usize>, &'static str)> {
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
                Kind::DOT | Kind::COMMA | Kind::SEMICOLON => Some("operator"),
                _ => None,
            }?;
            (start < offset).then_some((start..offset, kind))
        })
        .collect()
}

fn generic_tokens(text: &str, python: bool) -> Vec<(ByteRange<usize>, &'static str)> {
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

impl WorkspaceLanguageProvider {
    pub(super) fn new(shared: SharedWorkspace, file: FileId) -> Self {
        let generation = shared.generation.get();
        Self {
            shared,
            file,
            generation,
        }
    }

    fn is_current(&self) -> bool {
        self.shared.generation.get() == self.generation
    }
}

impl CompletionProvider for WorkspaceLanguageProvider {
    fn completions(
        &self,
        _: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        if !self.is_current() {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        }
        let revision = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .map(|document| document.revision)
            .unwrap_or_default();
        let receiver: async_channel::Receiver<Result<Vec<WorkspaceCompletion>, String>> = self
            .shared
            .session
            .borrow()
            .as_ref()
            .filter(|_| self.is_current())
            .map(|session| {
                session.analysis.completions(
                    self.file,
                    TextSize::from(offset.min(u32::MAX as usize) as u32),
                    revision,
                )
            })
            .unwrap_or_else(closed_receiver);
        cx.background_executor().spawn(async move {
            let completions = match receiver.recv().await {
                Ok(Ok(completions)) => completions,
                Ok(Err(error)) => return Err(anyhow::anyhow!(error)),
                Err(_) => return Ok(CompletionResponse::Array(Vec::new())),
            };
            let items = completions
                .into_iter()
                .map(|completion| CompletionItem {
                    kind: Some(match completion.detail.as_str() {
                        "Keyword" => CompletionItemKind::KEYWORD,
                        "Module" => CompletionItemKind::MODULE,
                        "Port" | "Parameter" | "Local symbol" => CompletionItemKind::VARIABLE,
                        _ => CompletionItemKind::TEXT,
                    }),
                    label: completion.label,
                    detail: Some(completion.detail),
                    ..CompletionItem::default()
                })
                .collect();
            Ok(CompletionResponse::Array(items))
        })
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        self.is_current() && (new_text.ends_with('.') || new_text.ends_with(':'))
    }
}

impl HoverProvider for WorkspaceLanguageProvider {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Option<Hover>>> {
        if !self.is_current() {
            return Task::ready(Ok(None));
        }
        let text = text.to_string();
        let revision = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .map(|document| document.revision)
            .unwrap_or_default();
        let receiver: async_channel::Receiver<Result<Option<WorkspaceHover>, String>> = self
            .shared
            .session
            .borrow()
            .as_ref()
            .filter(|_| self.is_current())
            .map(|session| {
                session.analysis.hover(
                    self.file,
                    TextSize::from(offset.min(u32::MAX as usize) as u32),
                    revision,
                )
            })
            .unwrap_or_else(closed_receiver);
        cx.background_executor().spawn(async move {
            let hover = match receiver.recv().await {
                Ok(Ok(hover)) => hover,
                Ok(Err(error)) => return Err(anyhow::anyhow!(error)),
                Err(_) => return Ok(None),
            };
            Ok(hover.map(|hover| {
                let index = LineIndex::new(&text);
                Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::PlainText,
                        value: hover.text,
                    }),
                    range: Some(range_to_lsp(&index, hover.range)),
                }
            }))
        })
    }
}

impl DefinitionProvider for WorkspaceLanguageProvider {
    fn definitions(
        &self,
        _: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Vec<LocationLink>>> {
        if !self.is_current() {
            return Task::ready(Ok(Vec::new()));
        }
        let revision = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .map(|document| document.revision)
            .unwrap_or_default();
        let receiver: async_channel::Receiver<
            Result<Option<super::analysis::DefinitionTarget>, String>,
        > = self
            .shared
            .session
            .borrow()
            .as_ref()
            .filter(|_| self.is_current())
            .map(|session| {
                session.analysis.definition(
                    self.file,
                    TextSize::from(offset.min(u32::MAX as usize) as u32),
                    revision,
                )
            })
            .unwrap_or_else(closed_receiver);
        cx.background_executor().spawn(async move {
            let target = match receiver.recv().await {
                Ok(Ok(target)) => target,
                Ok(Err(error)) => return Err(anyhow::anyhow!(error)),
                Err(_) => return Ok(Vec::new()),
            };
            let Some(target) = target else {
                return Ok(Vec::new());
            };
            let Some(uri) = uri_for_path(&target.path) else {
                return Ok(Vec::new());
            };
            let range = range_to_lsp(&LineIndex::new(&target.text), target.range);
            Ok(vec![LocationLink {
                origin_selection_range: None,
                target_uri: uri,
                target_range: range,
                target_selection_range: range,
            }])
        })
    }
}

fn closed_receiver<T: Send + 'static>() -> async_channel::Receiver<Result<T, String>> {
    let (sender, receiver) = async_channel::bounded(1);
    drop(sender);
    receiver
}

pub(super) fn show_document_handler(
    shared: SharedWorkspace,
    shell: WeakEntity<WorkspaceShell>,
) -> ShowDocumentHandler {
    let generation = shared.generation.get();
    Rc::new(move |params, window, cx| {
        if shared.generation.get() != generation {
            return false;
        }
        let file = shared
            .documents
            .borrow()
            .iter()
            .find(|document| uri_for_path(&document.path).as_ref() == Some(&params.uri))
            .map(|document| document.id);
        let Some(file) = file else {
            return false;
        };
        if shell.upgrade().is_none() {
            return false;
        }
        let selection = params.selection;
        let shared = shared.clone();
        let shell = shell.clone();
        // GPUI calls this handler while the originating editor is leased. The
        // destination can be that same editor, so navigate after it is released.
        window.defer(cx, move |window, cx| {
            if shared.generation.get() != generation {
                return;
            }
            let Some(document) = shared.documents.borrow().get(file).cloned() else {
                return;
            };
            let _ = shell.update(cx, |shell, cx| {
                *shared.active_file.borrow_mut() = Some(file);
                if let Some(editor_panel) = shell.open_file(file, window, cx)
                    && let Some(selection) = selection.as_ref()
                {
                    let index = LineIndex::new(&document.text);
                    if let Some(offset) = index.offset_utf16(
                        selection.start.line as usize,
                        selection.start.character as usize,
                    ) {
                        let editor = editor_panel.read(cx).editor.clone();
                        editor.update(cx, |state, cx| {
                            let offset = usize::from(offset);
                            state.set_selected_range(offset..offset, cx);
                        });
                    }
                }
            });
        });
        true
    })
}

fn uri_for_path(path: &Path) -> Option<Uri> {
    let path_text = path.to_string_lossy();
    if path_text.starts_with("alchitry-component:") || path_text.contains("://") {
        return path_text.parse().ok();
    }
    Url::from_file_path(path).ok()?.as_str().parse().ok()
}

fn range_to_lsp(index: &LineIndex, range: TextRange) -> Range {
    let (start_line, start_character) = index.line_col_utf16(range.start());
    let (end_line, end_character) = index.line_col_utf16(range.end());
    Range::new(
        Position::new(start_line as u32, start_character as u32),
        Position::new(end_line as u32, end_character as u32),
    )
}

#[cfg(test)]
mod tests {
    use super::{AlchitryHighlighter, acf_tokens, generic_tokens, lucid_tokens};
    use gpui_kit::{
        HighlightStyle,
        base::input::{HighlightStyleResolver, InputHighlighter},
    };

    struct NoStyles;

    impl HighlightStyleResolver for NoStyles {
        fn style(&self, _: &str) -> Option<HighlightStyle> {
            None
        }
    }

    fn assert_ranges_cover_text(source: &str, tokens: Vec<(std::ops::Range<usize>, &'static str)>) {
        let highlighter = AlchitryHighlighter {
            language: "lucid".into(),
            source: source.to_owned(),
            tokens,
        };
        let styles = highlighter.styles(&(0..source.len()), &NoStyles);
        assert_eq!(styles.first().map(|(range, _)| range.start), Some(0));
        assert_eq!(
            styles.last().map(|(range, _)| range.end),
            Some(source.len())
        );
        assert!(
            styles
                .windows(2)
                .all(|pair| pair[0].0.end == pair[1].0.start)
        );
    }

    #[test]
    fn lucid_and_acf_token_ranges_cover_unicode_text_without_byte_drift() {
        let lucid = "module top () { // 😀\n    sig ready\n}\n";
        let tokens = lucid_tokens(lucid);
        assert_ranges_cover_text(lucid, tokens.clone());
        let emoji = lucid.find("😀").unwrap();
        assert!(
            tokens.iter().any(|(range, kind)| *kind == "comment"
                && range.start <= emoji
                && emoji < range.end)
        );

        let acf = "// pin mapping 😀\npin A1 { LOC = \"P1\"; }\n";
        assert_ranges_cover_text(acf, acf_tokens(acf));
    }

    #[test]
    fn systemverilog_and_python_lexers_classify_language_tokens() {
        let sv_text = "module Top; logic ready; initial $display(\"ok\"); endmodule";
        let system_verilog = generic_tokens(sv_text, false);
        assert!(system_verilog.iter().any(|(_, kind)| *kind == "keyword"));
        assert!(system_verilog.iter().any(|(_, kind)| *kind == "type"));
        assert!(system_verilog.iter().any(|(_, kind)| *kind == "function"));
        let ready = sv_text.find("ready").unwrap();
        assert!(!system_verilog.iter().any(|(range, _)| range.start == ready));

        let py_text = "def test_value(): return 42 # test";
        let python = generic_tokens(py_text, true);
        assert!(python.iter().any(|(_, kind)| *kind == "keyword"));
        assert!(python.iter().any(|(_, kind)| *kind == "number"));
        assert!(python.iter().any(|(_, kind)| *kind == "comment"));
        let test_value = py_text.find("test_value").unwrap();
        assert!(!python.iter().any(|(range, _)| range.start == test_value));
    }

    #[test]
    fn lucid_uses_labs_declaration_and_value_categories() {
        let text = "module top #(STAGES = 4) { input signed sig a; counter ctr(#DIV(1)); always { a = 1.5 + 2; } }";
        let tokens = lucid_tokens(text);
        let kind_for = |word: &str| {
            let start = text.find(word).unwrap();
            tokens
                .iter()
                .find(|(range, _)| range.start == start)
                .map(|(_, kind)| *kind)
        };
        assert_eq!(kind_for("module"), Some("module"));
        assert_eq!(kind_for("input"), Some("declaration"));
        assert_eq!(kind_for("signed"), Some("signed"));
        assert_eq!(kind_for("always"), Some("keyword"));
        assert_eq!(kind_for("1.5"), Some("real"));
        assert_eq!(kind_for("2"), Some("number"));
        assert_eq!(kind_for(";"), Some("punctuation"));
        assert_eq!(kind_for("#("), Some("operator"));
        assert_eq!(kind_for("#DIV"), Some("operator"));
        assert_eq!(kind_for("DIV"), Some("constant"));
        assert_eq!(kind_for("top"), None);
        assert_eq!(kind_for("a;"), None);
        assert_eq!(kind_for("counter"), None);
        assert_eq!(kind_for("ctr"), None);
    }

    #[test]
    fn acf_keeps_port_names_unhighlighted() {
        let text = "STANDARD(LVCMOS33), SIDE(TOP) { pin clk CLOCK FREQUENCY(100MHz); }";
        let tokens = acf_tokens(text);
        let kind_for = |word: &str| {
            let start = text.find(word).unwrap();
            tokens
                .iter()
                .find(|(range, _)| range.start == start)
                .map(|(_, kind)| *kind)
        };
        assert_eq!(kind_for("pin"), Some("declaration"));
        assert_eq!(kind_for("SIDE"), Some("keyword"));
        assert_eq!(kind_for("TOP"), Some("constant"));
        assert_eq!(kind_for("100MHz"), Some("number"));
        assert_eq!(kind_for("clk"), None);
    }
}
