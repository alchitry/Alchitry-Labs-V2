#[path = "theme.rs"]
pub(super) mod theme;

use std::{ops::Range as ByteRange, path::Path, rc::Rc, time::Duration};

use alchitry_diagnostics::FileId;
use alchitry_project::{
    WorkspaceCompletion, WorkspaceHover,
    lsp_convert::{LineIndex, to_lsp_completion, to_lsp_hover, to_lsp_range},
};
use gpui_kit::{
    HighlightStyle, SharedString,
    base::input::{
        CompletionProvider, DefinitionProvider, EditorState, FoldRange, HoverProvider, InputEdit,
        InputHighlighter, InputHighlighterFactory, Rope, ShowDocumentHandler,
    },
    *,
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, Hover, LocationLink,
    TextEdit, Uri,
};
use text_size::{TextRange, TextSize};
use url::Url;

use super::workspace::{SharedWorkspace, WorkspaceShell};

const HOVER_DELAY: Duration = Duration::from_millis(500);
const DIAGNOSTIC_HOVER_DELAY: Duration = Duration::from_millis(400);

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

pub(super) fn highlight_code_block(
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

    fn has_diagnostic_at(&self, offset: usize) -> bool {
        self.shared.diagnostics.borrow().iter().any(|diagnostic| {
            if diagnostic.file != self.file {
                return false;
            }
            let start = u32::from(diagnostic.range.start()) as usize;
            let end = u32::from(diagnostic.range.end()) as usize;
            if end > start {
                offset >= start && offset < end
            } else {
                offset == start
            }
        })
    }
}

fn completion_prefix_start(text: &str, offset: usize) -> Option<usize> {
    let before_cursor = text.get(..offset)?;
    Some(
        before_cursor
            .char_indices()
            .rev()
            .take_while(|(_, character)| character.is_alphanumeric() || *character == '_')
            .last()
            .map(|(offset, _)| offset)
            .unwrap_or(before_cursor.len()),
    )
}

fn is_completion_trigger(new_text: &str) -> bool {
    new_text.chars().last().is_some_and(|character| {
        character.is_alphanumeric() || matches!(character, '_' | '.' | ':' | '#')
    })
}

fn completion_item_with_edit(
    completion: &WorkspaceCompletion,
    text: &str,
    offset: usize,
) -> Option<lsp_types::CompletionItem> {
    let prefix_start = completion_prefix_start(text, offset)?;
    let range = TextRange::new(
        TextSize::from(u32::try_from(prefix_start).ok()?),
        TextSize::from(u32::try_from(offset).ok()?),
    );
    let mut item = to_lsp_completion(completion);
    item.text_edit = Some(CompletionTextEdit::Edit(TextEdit {
        range: to_lsp_range(&LineIndex::new(text), range),
        new_text: completion
            .insert_text
            .clone()
            .unwrap_or_else(|| completion.label.clone()),
    }));
    item.filter_text = Some(completion.label.clone());
    Some(item)
}

pub(super) fn fuzzy_completion_highlights(
    query: &str,
    item: &CompletionItem,
) -> Vec<ByteRange<usize>> {
    let ranges = gpui_kit::base::input::highlight_characters(query, item);
    if !ranges.is_empty() || !query.contains('.') {
        return ranges;
    }
    let member_query = query.rsplit('.').next().unwrap_or(query);
    gpui_kit::base::input::highlight_characters(member_query, item)
}

impl WorkspaceLanguageProvider {
    fn request_completions(
        &self,
        text: &str,
        cursor: usize,
    ) -> Option<async_channel::Receiver<Result<Vec<WorkspaceCompletion>, String>>> {
        if !self.is_current() {
            return None;
        }
        let revision = {
            let documents = self.shared.documents.borrow();
            let document = documents.get(self.file)?;
            if document.text != text {
                return None;
            }
            document.revision
        };
        self.shared.session.borrow().as_ref().map(|session| {
            session.analysis.completions(
                self.file,
                TextSize::from(cursor.min(u32::MAX as usize) as u32),
                revision,
            )
        })
    }
}

impl CompletionProvider for WorkspaceLanguageProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        if !self.is_current() {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        }
        let text = text.to_string();
        let cursor = offset.min(text.len());
        if completion_prefix_start(&text, cursor).is_none() {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        }
        let provider = self.clone();
        // The editor asks for completions while it is still applying the
        // keystroke, before its change event syncs the new text to the analysis
        // worker. Defer the request until that event has run so the worker
        // answers for the text that includes the typed character.
        cx.spawn(async move |cx| {
            let receiver = cx.update(|_| provider.request_completions(&text, cursor));
            let Some(receiver) = receiver else {
                return Ok(CompletionResponse::Array(Vec::new()));
            };
            let completions = match receiver.recv().await {
                Ok(Ok(completions)) => completions,
                Ok(Err(error)) => return Err(anyhow::anyhow!(error)),
                Err(_) => return Ok(CompletionResponse::Array(Vec::new())),
            };
            let items = completions
                .iter()
                .enumerate()
                .filter_map(|(index, completion)| {
                    let mut item = completion_item_with_edit(completion, &text, cursor)?;
                    item.sort_text = Some(format!("{index:08}"));
                    Some(item)
                })
                .collect();
            Ok(CompletionResponse::Array(items))
        })
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        self.is_current() && is_completion_trigger(new_text)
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
        let provider = self.clone();
        let text = text.to_string();
        let delay = if self.has_diagnostic_at(offset) {
            DIAGNOSTIC_HOVER_DELAY
        } else {
            HOVER_DELAY
        };
        cx.spawn(async move |cx| {
            cx.background_executor().timer(delay).await;
            let receiver = cx.update(|_| {
                if !provider.is_current() {
                    return None;
                }
                let revision = provider
                    .shared
                    .documents
                    .borrow()
                    .get(provider.file)
                    .map(|document| document.revision)
                    .unwrap_or_default();
                provider
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .filter(|_| provider.is_current())
                    .map(|session| {
                        session.analysis.hover(
                            provider.file,
                            TextSize::from(offset.min(u32::MAX as usize) as u32),
                            revision,
                        )
                    })
            });
            let Some(receiver) = receiver else {
                return Ok(None);
            };
            let hover = match receiver.recv().await {
                Ok(Ok(hover)) => hover,
                Ok(Err(error)) => return Err(anyhow::anyhow!(error)),
                Err(_) => return Ok(None),
            };
            let still_current = cx.update(|_| provider.is_current());
            if !still_current {
                return Ok(None);
            }
            Ok(hover.map(|hover| format_hover(&text, hover)))
        })
    }
}

pub(super) fn format_hover(text: &str, hover: WorkspaceHover) -> Hover {
    to_lsp_hover(&LineIndex::new(text), &hover)
}

impl DefinitionProvider for WorkspaceLanguageProvider {
    fn definitions(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Vec<LocationLink>>> {
        if !self.is_current() {
            return Task::ready(Ok(Vec::new()));
        }
        let source_text = text.to_string();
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
            let origin_selection_range = target.origin_range.map(|origin| {
                let origin_index = LineIndex::new(&source_text);
                to_lsp_range(&origin_index, origin)
            });
            let range = to_lsp_range(&LineIndex::new(&target.text), target.range);
            Ok(vec![LocationLink {
                origin_selection_range,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum BracketKind {
    Paren,
    Bracket,
    Brace,
    Angle,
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
        _ => collect_generic_brackets(text, language == "python"),
    }
}

fn collect_generic_brackets(text: &str, python: bool) -> Vec<BracketToken> {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut out = Vec::new();
    while index < bytes.len() {
        if python && bytes[index] == b'#' {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if !python && bytes[index..].starts_with(b"//") {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if !python && bytes[index..].starts_with(b"/*") {
            index += 2;
            while index < bytes.len() && !bytes[index..].starts_with(b"*/") {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }
        if bytes[index] == b'"' || (python && bytes[index] == b'\'') {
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

pub(super) fn matching_bracket_pair(
    language: &str,
    text: &str,
    cursor: usize,
) -> Option<(ByteRange<usize>, ByteRange<usize>)> {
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

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (idx, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

fn line_for_offset(starts: &[usize], offset: usize) -> usize {
    match starts.binary_search(&offset) {
        Ok(line) => line,
        Err(next) => next.saturating_sub(1),
    }
}

fn lucid_fold_ranges(text: &str) -> Vec<FoldRange> {
    use lucid_syntax::SyntaxKind as Kind;
    let starts = line_starts(text);
    let mut offset = 0;
    let mut stack: Vec<usize> = Vec::new();
    let mut folds = Vec::new();
    for token in lucid_syntax::lex(text) {
        let len = u32::from(token.len) as usize;
        let start = offset;
        offset += len;
        match token.kind {
            Kind::L_BRACE | Kind::C_OPEN | Kind::X_OPEN => {
                stack.push(line_for_offset(&starts, start))
            }
            Kind::R_BRACE => {
                if let Some(start_line) = stack.pop() {
                    let end_line = line_for_offset(&starts, start);
                    if end_line.saturating_sub(start_line) >= 2 {
                        folds.push(FoldRange::new(start_line, end_line));
                    }
                }
            }
            Kind::BLOCK_COMMENT => {
                let start_line = line_for_offset(&starts, start);
                let end_line = line_for_offset(&starts, offset.saturating_sub(1));
                if end_line.saturating_sub(start_line) >= 2 {
                    folds.push(FoldRange::new(start_line, end_line));
                }
            }
            _ => {}
        }
    }
    // Fold parenthesized sections spanning multiple lines: the parameter list
    // (e.g. `#( W = 8 )`) and port declaration list of each module, and the port
    // connection list of each instantiation (`mig_wrapper mig ( .ddr3_dq(...) ... )`).
    let parsed = lucid_syntax::parse(text);
    for node in parsed.syntax_node().descendants() {
        if matches!(
            node.kind(),
            Kind::PARAM_LIST | Kind::PORT_LIST | Kind::INST_CONS
        ) {
            let range = node.text_range();
            let start_line = line_for_offset(&starts, usize::from(range.start()));
            let end_line = line_for_offset(&starts, usize::from(range.end()).saturating_sub(1));
            if end_line > start_line {
                folds.push(FoldRange::new(start_line, end_line));
            }
        }
    }
    folds.sort_by_key(|fold| fold.start_line);
    folds.dedup_by_key(|fold| fold.start_line);
    folds
}

fn acf_fold_ranges(text: &str) -> Vec<FoldRange> {
    use acf_syntax::SyntaxKind as Kind;
    let starts = line_starts(text);
    let mut offset = 0;
    let mut stack: Vec<usize> = Vec::new();
    let mut folds = Vec::new();
    for token in acf_syntax::lex(text) {
        let len = u32::from(token.len) as usize;
        let start = offset;
        offset += len;
        match token.kind {
            Kind::L_BRACE => stack.push(line_for_offset(&starts, start)),
            Kind::R_BRACE => {
                if let Some(start_line) = stack.pop() {
                    let end_line = line_for_offset(&starts, start);
                    if end_line.saturating_sub(start_line) >= 2 {
                        folds.push(FoldRange::new(start_line, end_line));
                    }
                }
            }
            Kind::BLOCK_COMMENT => {
                let start_line = line_for_offset(&starts, start);
                let end_line = line_for_offset(&starts, offset.saturating_sub(1));
                if end_line.saturating_sub(start_line) >= 2 {
                    folds.push(FoldRange::new(start_line, end_line));
                }
            }
            _ => {}
        }
    }
    folds.sort_by_key(|fold| fold.start_line);
    folds.dedup_by_key(|fold| fold.start_line);
    folds
}

fn sv_fold_ranges(text: &str) -> Vec<FoldRange> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SvBlock {
        Brace,
        Begin,
        Module,
        Function,
        Task,
        Generate,
        Case,
    }
    let starts = line_starts(text);
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut stack: Vec<(SvBlock, usize)> = Vec::new();
    let mut folds = Vec::new();
    while index < bytes.len() {
        if bytes[index..].starts_with(b"//") {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            let start_line = line_for_offset(&starts, index);
            index += 2;
            while index < bytes.len() && !bytes[index..].starts_with(b"*/") {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            let end_line = line_for_offset(&starts, index.saturating_sub(1));
            if end_line.saturating_sub(start_line) >= 2 {
                folds.push(FoldRange::new(start_line, end_line));
            }
            continue;
        }
        if bytes[index] == b'"' {
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index = (index + 2).min(bytes.len());
                } else if bytes[index] == b'"' {
                    index += 1;
                    break;
                } else {
                    index += 1;
                }
            }
            continue;
        }
        if bytes[index] == b'{' {
            stack.push((SvBlock::Brace, line_for_offset(&starts, index)));
            index += 1;
            continue;
        }
        if bytes[index] == b'}' {
            if let Some(pos) = stack.iter().rposition(|(kind, _)| *kind == SvBlock::Brace) {
                let (_, start_line) = stack.remove(pos);
                let end_line = line_for_offset(&starts, index);
                if end_line.saturating_sub(start_line) >= 2 {
                    folds.push(FoldRange::new(start_line, end_line));
                }
            }
            index += 1;
            continue;
        }
        if bytes[index].is_ascii_alphabetic() || bytes[index] == b'_' {
            let word_start = index;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
            {
                index += 1;
            }
            let word = &text[word_start..index];
            let line = line_for_offset(&starts, word_start);
            let close_block = |stack: &mut Vec<(SvBlock, usize)>,
                               target: SvBlock,
                               end_line: usize,
                               folds: &mut Vec<FoldRange>| {
                if let Some(pos) = stack.iter().rposition(|(kind, _)| *kind == target) {
                    let (_, start_line) = stack.remove(pos);
                    if end_line.saturating_sub(start_line) >= 2 {
                        folds.push(FoldRange::new(start_line, end_line));
                    }
                }
            };
            match word {
                "begin" => stack.push((SvBlock::Begin, line)),
                "end" => close_block(&mut stack, SvBlock::Begin, line, &mut folds),
                "module" => stack.push((SvBlock::Module, line)),
                "endmodule" => close_block(&mut stack, SvBlock::Module, line, &mut folds),
                "function" => stack.push((SvBlock::Function, line)),
                "endfunction" => close_block(&mut stack, SvBlock::Function, line, &mut folds),
                "task" => stack.push((SvBlock::Task, line)),
                "endtask" => close_block(&mut stack, SvBlock::Task, line, &mut folds),
                "generate" => stack.push((SvBlock::Generate, line)),
                "endgenerate" => close_block(&mut stack, SvBlock::Generate, line, &mut folds),
                "case" | "casez" | "casex" => stack.push((SvBlock::Case, line)),
                "endcase" => close_block(&mut stack, SvBlock::Case, line, &mut folds),
                _ => {}
            }
            continue;
        }
        index += 1;
    }
    folds.sort_by_key(|fold| fold.start_line);
    folds.dedup_by_key(|fold| fold.start_line);
    folds
}

fn python_fold_ranges(text: &str) -> Vec<FoldRange> {
    let lines: Vec<&str> = text.lines().collect();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut folds = Vec::new();
    let mut last_non_empty_line = 0usize;
    for (line_idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        while let Some(&(open_indent, start_line)) = stack.last() {
            if indent <= open_indent {
                stack.pop();
                if last_non_empty_line.saturating_sub(start_line) >= 2 {
                    folds.push(FoldRange::new(start_line, last_non_empty_line));
                }
            } else {
                break;
            }
        }
        let code_part = trimmed.split('#').next().unwrap_or_default().trim_end();
        if code_part.ends_with(':') {
            stack.push((indent, line_idx));
        }
        last_non_empty_line = line_idx;
    }
    while let Some((_, start_line)) = stack.pop() {
        if last_non_empty_line.saturating_sub(start_line) >= 2 {
            folds.push(FoldRange::new(start_line, last_non_empty_line));
        }
    }
    folds.sort_by_key(|fold| fold.start_line);
    folds.dedup_by_key(|fold| fold.start_line);
    folds
}

#[cfg(test)]
mod tests {
    use super::{
        AlchitryHighlighter, acf_tokens, completion_item_with_edit, fuzzy_completion_highlights,
        generic_tokens, highlight_code_block, is_completion_trigger, lucid_fold_ranges,
        lucid_tokens, matching_bracket_pair, python_fold_ranges, sv_fold_ranges,
    };
    use gpui_kit::{
        HighlightStyle,
        base::input::{FoldRange, HighlightStyleResolver, InputHighlighter},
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
    fn completion_edits_replace_only_the_identifier_after_a_dot() {
        let completion = alchitry_project::WorkspaceCompletion {
            label: "output".to_owned(),
            kind: alchitry_project::CompletionKind::Port,
            detail: None,
            insert_text: None,
        };
        let item = completion_item_with_edit(&completion, "inst.ou", "inst.ou".len()).unwrap();
        let Some(lsp_types::CompletionTextEdit::Edit(edit)) = item.text_edit else {
            panic!("expected a completion text edit");
        };
        assert_eq!(edit.range.start.character, 5);
        assert_eq!(edit.range.end.character, 7);
        assert_eq!(edit.new_text, "output");
        assert_eq!(item.filter_text.as_deref(), Some("output"));

        let unicode_text = "😀inst.ou";
        let item =
            completion_item_with_edit(&completion, unicode_text, unicode_text.len()).unwrap();
        let Some(lsp_types::CompletionTextEdit::Edit(edit)) = item.text_edit else {
            panic!("expected a completion text edit");
        };
        assert_eq!(edit.range.start.character, 7);
    }

    #[test]
    fn completion_highlights_fuzzy_characters_and_member_suffixes() {
        let item = lsp_types::CompletionItem {
            label: "counter".to_owned(),
            ..lsp_types::CompletionItem::default()
        };
        assert_eq!(
            fuzzy_completion_highlights("cntr", &item),
            vec![0..1, 3..5, 6..7]
        );

        let member = lsp_types::CompletionItem {
            label: "child_output".to_owned(),
            ..lsp_types::CompletionItem::default()
        };
        assert_eq!(fuzzy_completion_highlights("inst.ou", &member), vec![6..8]);
    }

    #[test]
    fn completion_triggers_follow_identifier_characters_and_member_delimiters() {
        for character in ["a", "_", ".", ":", "#"] {
            assert!(is_completion_trigger(character));
        }
        for character in [" ", "=", "+"] {
            assert!(!is_completion_trigger(character));
        }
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
        assert_eq!(kind_for("("), Some("operator"));
        assert_eq!(kind_for(")"), Some("operator"));
        assert_eq!(kind_for("{"), Some("operator"));
        assert_eq!(kind_for("}"), Some("operator"));
    }

    #[test]
    fn lucid_bracket_matching_and_folding_cover_c_and_x_openers() {
        let text = "module top () {\n    always {\n        a = c{1,\n        2}\n    }\n}\n";
        let open = text.find("c{").unwrap();
        let close = text.find('}').unwrap();
        assert_eq!(
            matching_bracket_pair("lucid", text, open + 2),
            Some((open..open + 2, close..close + 1))
        );
        assert_eq!(
            matching_bracket_pair("lucid", text, close),
            Some((open..open + 2, close..close + 1))
        );

        let dup = "module top () {\n    always {\n        b = x{\n            1,\n            2\n        }\n    }\n}\n";
        let dup_open = dup.find("x{").unwrap();
        let dup_close = dup.find('}').unwrap();
        assert_eq!(
            matching_bracket_pair("lucid", dup, dup_open + 2),
            Some((dup_open..dup_open + 2, dup_close..dup_close + 1))
        );

        let folds = lucid_fold_ranges(dup);
        assert!(folds.contains(&FoldRange::new(2, 5)));
    }

    #[test]
    fn matching_bracket_pair_highlights_c_and_x_openers_with_caret_inside() {
        let text = "module top () {\n    always {\n        a = c{1, 2}\n    }\n}\n";
        let open = text.find("c{").unwrap();
        let close = text.find('}').unwrap();
        // A caret between `c` and `{` still highlights the pair.
        assert_eq!(
            matching_bracket_pair("lucid", text, open + 1),
            Some((open..open + 2, close..close + 1))
        );

        let dup = "module top () {\n    always {\n        b = x{1, 2}\n    }\n}\n";
        let dup_open = dup.find("x{").unwrap();
        let dup_close = dup.find('}').unwrap();
        assert_eq!(
            matching_bracket_pair("lucid", dup, dup_open + 1),
            Some((dup_open..dup_open + 2, dup_close..dup_close + 1))
        );

        // Single-character brackets are unaffected: the caret between `(` and `)`
        // still matches from either side.
        let parens = "module top () {\n    always {\n        led = clk\n    }\n}\n";
        let open_paren = parens.find('(').unwrap();
        let close_paren = parens.find(')').unwrap();
        assert_eq!(
            matching_bracket_pair("lucid", parens, open_paren + 1),
            Some((open_paren..open_paren + 1, close_paren..close_paren + 1))
        );
    }

    #[test]
    fn lucid_fold_ranges_cover_module_port_declaration_section() {
        let text = "module top (\n    input clk,\n    output led\n) {\n    always {\n        led = clk\n    }\n}\n";
        let folds = lucid_fold_ranges(text);
        // The port list folds from the `module top (` line down to the `)` line.
        assert!(folds.contains(&FoldRange::new(0, 3)));
        // The module body still folds as before.
        assert!(folds.contains(&FoldRange::new(4, 6)));

        // A port list after a parameter list folds from its own `(` line (the
        // parameter list folds separately), and a single-line port list is not a
        // fold candidate at all.
        let with_params = "module top #(\n    W = 8\n) (\n    input clk,\n    output led\n) {\n    led = clk\n}\n";
        let param_folds = lucid_fold_ranges(with_params);
        assert!(param_folds.contains(&FoldRange::new(2, 5)));
        assert!(param_folds.contains(&FoldRange::new(0, 2)));

        let single = "module top (input clk) {\n    led = clk\n}\n";
        assert_eq!(
            lucid_fold_ranges(single),
            vec![FoldRange::new(0, 2)],
            "only the module body folds when the port list is on one line"
        );
    }

    #[test]
    fn lucid_fold_ranges_cover_module_instantiation_port_connections() {
        let text = concat!(
            "module top (input clk) {\n",
            "    mig_wrapper mig (\n",
            "        .ddr3_dq(ddr3_dq),\n",
            "        .sys_rst(!clk_wiz.locked), // reset when clk_wiz isn't locked\n",
            "        .clk_ref(clk_wiz.clk_200)\n",
            "    )\n",
            "    led = clk\n",
            "}\n",
        );
        let folds = lucid_fold_ranges(text);
        // The port connection list folds from the `mig (` line down to `)`.
        assert!(folds.contains(&FoldRange::new(1, 5)));
        // The module body still folds as before.
        assert!(folds.contains(&FoldRange::new(0, 7)));

        // Single-line port connections are not a fold candidate.
        let single = "module top (input clk) {\n    wrapper mig (.clk(clk))\n    led = clk\n}\n";
        assert_eq!(
            lucid_fold_ranges(single),
            vec![FoldRange::new(0, 3)],
            "only the module body folds when the connection list is on one line"
        );
    }

    #[test]
    fn lucid_fold_ranges_cover_module_parameter_declarations() {
        let text = concat!(
            "module top #(\n",
            "    W = 8,\n",
            "    D: D > 0\n",
            ") (\n",
            "    input clk\n",
            ") {\n",
            "    led = clk\n",
            "}\n",
        );
        let folds = lucid_fold_ranges(text);
        // The parameter list folds from the `#(` line down to its `)` line.
        assert!(folds.contains(&FoldRange::new(0, 3)));
        // The port list and module body still fold as before.
        assert!(folds.contains(&FoldRange::new(3, 5)));
        assert!(folds.contains(&FoldRange::new(5, 7)));

        // A single-line parameter list is not a fold candidate.
        let single = "module top #(W = 8) (input clk) {\n    led = clk\n}\n";
        assert_eq!(
            lucid_fold_ranges(single),
            vec![FoldRange::new(0, 2)],
            "only the module body folds when the parameter list is on one line"
        );
    }

    #[test]
    fn fold_ranges_cover_lucid_sv_and_python_blocks() {
        let lucid = "module top () {\n    always {\n        led = 0\n    }\n}\n";
        let lucid_folds = lucid_fold_ranges(lucid);
        assert_eq!(
            lucid_folds,
            vec![FoldRange::new(0, 4), FoldRange::new(1, 3)]
        );

        let sv = "module top;\n    always_comb begin\n        a = 1;\n    end\nendmodule\n";
        let sv_folds = sv_fold_ranges(sv);
        assert_eq!(sv_folds, vec![FoldRange::new(0, 4), FoldRange::new(1, 3)]);

        let py = "def test_case():\n    x = 1\n    return x\n";
        let py_folds = python_fold_ranges(py);
        assert_eq!(py_folds, vec![FoldRange::new(0, 2)]);
    }

    #[test]
    fn matching_bracket_pair_handles_nested_and_ignores_comments_and_strings() {
        let lucid = "module top () { // (\n    sig x[8]\n    always { x = \"(\" }\n}\n";
        let open_paren = lucid.find('(').unwrap();
        let close_paren = lucid.find(')').unwrap();
        assert_eq!(
            matching_bracket_pair("lucid", lucid, open_paren),
            Some((open_paren..open_paren + 1, close_paren..close_paren + 1))
        );
        assert_eq!(
            matching_bracket_pair("lucid", lucid, close_paren + 1),
            Some((open_paren..open_paren + 1, close_paren..close_paren + 1))
        );

        let outer_open = lucid.find('{').unwrap();
        let outer_close = lucid.rfind('}').unwrap();
        assert_eq!(
            matching_bracket_pair("lucid", lucid, outer_open),
            Some((outer_open..outer_open + 1, outer_close..outer_close + 1))
        );

        let string_paren = lucid.rfind('(').unwrap();
        assert_eq!(matching_bracket_pair("lucid", lucid, string_paren), None);
    }

    #[test]
    fn matching_bracket_pair_prefers_inner_then_left_bracket() {
        // (|()) prefers the inner opening bracket on the right.
        assert_eq!(
            matching_bracket_pair("lucid", "(())", 1),
            Some((1..2, 2..3))
        );
        // (()|) prefers the inner closing bracket on the left.
        assert_eq!(
            matching_bracket_pair("lucid", "(())", 3),
            Some((1..2, 2..3))
        );
        // ()|() prefers the left pair.
        assert_eq!(
            matching_bracket_pair("lucid", "()()", 2),
            Some((0..1, 1..2))
        );
        // (|) and the outer edges still match.
        assert_eq!(matching_bracket_pair("lucid", "()", 1), Some((0..1, 1..2)));
        assert_eq!(
            matching_bracket_pair("lucid", "(())", 0),
            Some((0..1, 3..4))
        );
        assert_eq!(
            matching_bracket_pair("lucid", "(())", 4),
            Some((0..1, 3..4))
        );
        // An unmatched neighbour falls back to the matched one.
        assert_eq!(matching_bracket_pair("lucid", "]()", 1), Some((1..2, 2..3)));
    }

    #[test]
    fn matching_bracket_pair_handles_angle_brackets_on_struct_types_and_ignores_comparisons() {
        let lucid = "module top () {\n    sig s<Types.packet>\n    always {\n        if (1 < 2 && 3 > 1) {\n            s = <Types.packet>(.valid(1))\n        }\n    }\n}\n";
        let open_angle = lucid.find('<').unwrap();
        let close_angle = lucid.find('>').unwrap();
        assert_eq!(
            matching_bracket_pair("lucid", lucid, open_angle),
            Some((open_angle..open_angle + 1, close_angle..close_angle + 1))
        );
        assert_eq!(
            matching_bracket_pair("lucid", lucid, close_angle + 1),
            Some((open_angle..open_angle + 1, close_angle..close_angle + 1))
        );

        let cmp_lt = lucid.find("1 < 2").unwrap() + 2;
        assert_eq!(matching_bracket_pair("lucid", lucid, cmp_lt), None);
        let cmp_gt = lucid.find("3 > 1").unwrap() + 2;
        assert_eq!(matching_bracket_pair("lucid", lucid, cmp_gt), None);
    }

    #[test]
    fn highlight_code_block_colors_lucid_declaration() {
        let styles = highlight_code_block("lucid", "sig count[8]");
        assert!(styles.iter().any(|(_, style)| style.color.is_some()));
    }
}
