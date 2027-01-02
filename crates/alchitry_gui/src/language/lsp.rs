use std::{ops::Range as ByteRange, path::Path, rc::Rc, time::Duration};

use alchitry_diagnostics::FileId;
use alchitry_lsp::lsp_convert::{
    LineIndex, to_lsp_completion, to_lsp_hover, to_lsp_inlay_hint, to_lsp_range,
};
use alchitry_project::{WorkspaceCompletion, WorkspaceHover};
use gpui_kit::{
    base::input::{
        CompletionProvider, DefinitionProvider, HoverProvider, InlayHintProvider, Rope,
        ShowDocumentHandler,
    },
    *,
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, Hover, InlayHint,
    LocationLink, TextEdit, Uri,
};
use text_size::{TextRange, TextSize};
use url::Url;

use crate::workspace::{SharedWorkspace, WorkspaceShell};

const HOVER_DELAY: Duration = Duration::from_millis(500);
const DIAGNOSTIC_HOVER_DELAY: Duration = Duration::from_millis(400);

#[derive(Clone)]
pub(crate) struct WorkspaceLanguageProvider {
    shared: SharedWorkspace,
    file: FileId,
    generation: u64,
}

impl WorkspaceLanguageProvider {
    pub(crate) fn new(shared: SharedWorkspace, file: FileId) -> Self {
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
    let mut start = before_cursor
        .char_indices()
        .rev()
        .take_while(|(_, character)| character.is_alphanumeric() || matches!(character, '_' | '$'))
        .last()
        .map(|(offset, _)| offset)
        .unwrap_or(before_cursor.len());
    if start > 0 && before_cursor.as_bytes().get(start - 1) == Some(&b'`') {
        start -= 1;
    }
    Some(start)
}

pub(super) fn is_completion_trigger(new_text: &str) -> bool {
    matches!(new_text, "[]" | "()")
        || new_text.chars().last().is_some_and(|character| {
            character.is_alphanumeric()
                || matches!(character, '_' | '.' | ':' | '#' | '[' | '(' | '`' | '$')
        })
}

pub(super) fn completion_item_with_edit(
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

pub(crate) fn fuzzy_completion_highlights(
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
        let initial_revision = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .map(|document| document.revision);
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
                let current_revision = provider
                    .shared
                    .documents
                    .borrow()
                    .get(provider.file)
                    .map(|document| document.revision);
                if current_revision != initial_revision {
                    return None;
                }
                let revision = current_revision.unwrap_or_default();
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
            let still_current = cx.update(|_| {
                provider.is_current()
                    && provider
                        .shared
                        .documents
                        .borrow()
                        .get(provider.file)
                        .map(|document| document.revision)
                        == initial_revision
            });
            if !still_current {
                return Ok(None);
            }
            Ok(hover.map(|hover| format_hover(&text, hover)))
        })
    }
}

pub(crate) fn format_hover(text: &str, hover: WorkspaceHover) -> Hover {
    to_lsp_hover(&LineIndex::new(text), &hover)
}

impl InlayHintProvider for WorkspaceLanguageProvider {
    fn inlay_hints(
        &self,
        text: &Rope,
        range: ByteRange<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Vec<InlayHint>>> {
        if !self.is_current() {
            return Task::ready(Ok(Vec::new()));
        }
        let text = text.to_string();
        // Fast-path: skip scheduling worker hops for non-HLS files.
        if !text.contains("hls") {
            return Task::ready(Ok(Vec::new()));
        }
        let provider = self.clone();
        let initial_revision = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .map(|document| document.revision);
        let text_range = TextRange::new(
            TextSize::from(range.start.min(u32::MAX as usize) as u32),
            TextSize::from(range.end.min(u32::MAX as usize) as u32),
        );
        cx.spawn(async move |cx| {
            let receiver = cx.update(|_| {
                if !provider.is_current() {
                    return None;
                }
                let current_revision = provider
                    .shared
                    .documents
                    .borrow()
                    .get(provider.file)
                    .map(|document| document.revision);
                if current_revision != initial_revision {
                    return None;
                }
                let revision = current_revision.unwrap_or_default();
                provider
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .filter(|_| provider.is_current())
                    .map(|session| {
                        session
                            .analysis
                            .inlay_hints(provider.file, Some(text_range), revision)
                    })
            });
            let Some(receiver) = receiver else {
                return Ok(Vec::new());
            };
            let hints = match receiver.recv().await {
                Ok(Ok(hints)) => hints,
                Ok(Err(error)) => return Err(anyhow::anyhow!(error)),
                Err(_) => return Ok(Vec::new()),
            };
            let still_current = cx.update(|_| {
                provider.is_current()
                    && provider
                        .shared
                        .documents
                        .borrow()
                        .get(provider.file)
                        .map(|document| document.revision)
                        == initial_revision
            });
            if !still_current {
                return Ok(Vec::new());
            }
            let index = LineIndex::new(&text);
            Ok(hints
                .iter()
                .map(|hint| to_lsp_inlay_hint(&index, hint))
                .collect())
        })
    }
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
            Result<Option<crate::services::analysis::DefinitionTarget>, String>,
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

pub(crate) fn show_document_handler(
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
                if let Some(selection) = selection.as_ref()
                    && let Some(offset) = LineIndex::new(&document.text).offset_utf16(
                        selection.start.line as usize,
                        selection.start.character as usize,
                    )
                {
                    shell.open_file_at_offset(file, usize::from(offset), window, cx);
                } else {
                    shell.open_file(file, window, cx);
                }
            });
        });
        true
    })
}

pub(super) fn uri_for_path(path: &Path) -> Option<Uri> {
    let path_text = path.to_string_lossy();
    if let Some(rest) = path_text.strip_prefix("alchitry-component:") {
        let encoded = format!("alchitry-component:{}", percent_encode_uri_path(rest));
        return encoded.parse().ok();
    }
    if path_text.contains("://") {
        return path_text.parse().ok();
    }
    Url::from_file_path(path).ok()?.as_str().parse().ok()
}

fn percent_encode_uri_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for byte in path.bytes() {
        let unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/');
        if unreserved {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}
