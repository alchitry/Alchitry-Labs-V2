use std::{collections::HashMap, rc::Rc};

use crate::language::{WorkspaceLanguageProvider, highlighter_factory, show_document_handler};
use alchitry_diagnostics::FileId;
use alchitry_project::Language;
use gpui_kit::{
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        dock::{BasePanel, Panel, PanelEvent},
        input::{Editor, EditorState, InputEvent, TabSize},
    },
    *,
};

use super::shared::{SharedWorkspace, SplitOrientation};

pub(crate) struct EditorPanel {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) shared: SharedWorkspace,
    pub(crate) editors: HashMap<FileId, Vec<Entity<EditorState>>>,
    pub(crate) subscriptions: HashMap<FileId, Vec<Subscription>>,
    pub(crate) open_tabs: Vec<FileId>,
    pub(crate) split: Option<SplitOrientation>,
}
impl EventEmitter<PanelEvent> for EditorPanel {}
impl EventEmitter<DocumentChanged> for EditorPanel {}

#[derive(Clone, Debug)]
pub(crate) struct DocumentChanged;

impl Focusable for EditorPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for EditorPanel {
    fn panel_name(&self) -> &'static str {
        "EditorPanel"
    }
}

impl Panel for EditorPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.shared
            .active_file
            .borrow()
            .and_then(|id| {
                self.shared.documents.borrow().get(id).map(|document| {
                    format!(
                        "{}{}",
                        document
                            .path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy(),
                        if document.dirty { " *" } else { "" }
                    )
                })
            })
            .unwrap_or_else(|| "Editor".to_owned())
    }
}

impl EditorPanel {
    pub(crate) fn reset(&mut self) {
        self.subscriptions.clear();
        self.editors.clear();
        self.open_tabs.clear();
        self.split = None;
    }

    pub(crate) fn open_file(&mut self, file: FileId, window: &mut Window, cx: &mut Context<Self>) {
        *self.shared.active_file.borrow_mut() = Some(file);
        if !self.open_tabs.contains(&file) {
            self.open_tabs.push(file);
        }
        let Some(document) = self.shared.documents.borrow().get(file).cloned() else {
            cx.notify();
            return;
        };
        let wanted = if self.split.is_some() { 2 } else { 1 };
        while self.editors.get(&file).map_or(0, Vec::len) < wanted {
            let language = editor_language(document.language);
            let editor = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language(language)
                    .line_number(true)
                    .folding(true)
                    .tab_size(TabSize {
                        tab_size: 4,
                        hard_tabs: false,
                    })
                    .default_value(document.text.clone())
            });
            let provider = Rc::new(WorkspaceLanguageProvider::new(self.shared.clone(), file));
            let shared = self.shared.clone();
            let editor_panel = cx.entity().downgrade();
            let show_document = show_document_handler(shared, editor_panel);
            editor.update(cx, |state, cx| {
                state.set_highlighter_factory(highlighter_factory(), cx);
                state.set_highlighter(language, cx);
                state.lsp_mut().completion_provider = Some(provider.clone());
                state.lsp_mut().hover_provider = Some(provider.clone());
                state.lsp_mut().definition_provider = Some(provider);
                state.lsp_mut().show_document = Some(show_document);
            });
            let subscription = cx.subscribe(&editor, move |this, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.update_document(file, state.read(cx).value().to_string(), cx);
                }
            });
            self.editors.entry(file).or_default().push(editor);
            self.subscriptions
                .entry(file)
                .or_default()
                .push(subscription);
        }
        cx.notify();
    }

    pub(crate) fn split(
        &mut self,
        orientation: SplitOrientation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = *self.shared.active_file.borrow() else {
            return;
        };
        self.split = Some(orientation);
        self.open_file(file, window, cx);
    }

    pub(crate) fn close_split(&mut self, cx: &mut Context<Self>) {
        self.split = None;
        for editors in self.editors.values_mut() {
            editors.truncate(1);
        }
        for subscriptions in self.subscriptions.values_mut() {
            subscriptions.truncate(1);
        }
        cx.notify();
    }

    fn close_tab(&mut self, file: FileId, cx: &mut Context<Self>) {
        self.open_tabs.retain(|candidate| *candidate != file);
        self.editors.remove(&file);
        self.subscriptions.remove(&file);
        if *self.shared.active_file.borrow() == Some(file) {
            *self.shared.active_file.borrow_mut() = self.open_tabs.last().copied();
        }
        cx.notify();
    }

    fn update_document(&mut self, file: FileId, text: String, cx: &mut Context<Self>) {
        if !self
            .shared
            .documents
            .borrow_mut()
            .update_text(file, text.clone())
        {
            return;
        }
        let Some(document) = self.shared.documents.borrow().get(file).cloned() else {
            return;
        };
        if let Some(session) = self.shared.session.borrow().as_ref() {
            match session.analysis.update_document(
                document.id,
                document.path.clone(),
                text,
                document.role,
                document.revision,
            ) {
                Ok(_) => {
                    *self.shared.status.borrow_mut() = format!(
                        "Analyzing {} · revision {}",
                        document.path.display(),
                        document.revision
                    );
                }
                Err(error) => {
                    *self.shared.status.borrow_mut() = format!("Analysis update failed: {error}");
                }
            }
        }
        cx.emit(DocumentChanged);
        cx.notify();
    }
}
impl Render for EditorPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(file) = *self.shared.active_file.borrow() else {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .text_sm()
                .child("Open or create a project, then select a source file.");
        };
        self.synchronize_views(window, cx);
        let Some(editors) = self.editors.get(&file) else {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .text_sm()
                .child("Select a project file to open it.");
        };
        let read_only = self
            .shared
            .documents
            .borrow()
            .get(file)
            .is_some_and(|document| document.read_only);
        let mut tabs = div()
            .flex()
            .flex_row()
            .items_center()
            .h(px(34.))
            .bg(cx.theme().tab_bar);
        for tab in self.open_tabs.clone() {
            let Some(document) = self.shared.documents.borrow().get(tab).cloned() else {
                continue;
            };
            let label = format!(
                "{}{}",
                document
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                if document.dirty { " *" } else { "" }
            );
            tabs = tabs.child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        Button::new(format!("editor-tab-{}", tab.0))
                            .ghost()
                            .label(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                *this.shared.active_file.borrow_mut() = Some(tab);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(format!("close-editor-tab-{}", tab.0))
                            .ghost()
                            .label("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_tab(tab, cx);
                            })),
                    ),
            );
        }
        let mut editor_content = div()
            .flex()
            .size_full()
            .font_family("JetBrains Mono")
            .text_size(px(13.));
        match (self.split, editors.as_slice()) {
            (Some(SplitOrientation::Horizontal), [first, second, ..]) => {
                editor_content = editor_content
                    .flex_row()
                    .child(
                        Editor::new(first)
                            .aria_label("Primary source editor")
                            .size_full()
                            .readonly(read_only),
                    )
                    .child(
                        Editor::new(second)
                            .aria_label("Secondary source editor")
                            .size_full()
                            .readonly(read_only),
                    );
            }
            (Some(SplitOrientation::Vertical), [first, second, ..]) => {
                editor_content = editor_content
                    .flex_col()
                    .child(
                        Editor::new(first)
                            .aria_label("Primary source editor")
                            .size_full()
                            .readonly(read_only),
                    )
                    .child(
                        Editor::new(second)
                            .aria_label("Secondary source editor")
                            .size_full()
                            .readonly(read_only),
                    );
            }
            (_, [editor, ..]) => {
                editor_content = editor_content.child(
                    Editor::new(editor)
                        .aria_label("Primary source editor")
                        .size_full()
                        .readonly(read_only),
                );
            }
            _ => {}
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(tabs)
            .child(editor_content)
    }
}
impl EditorPanel {
    fn synchronize_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let documents = self
            .shared
            .documents
            .borrow()
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        for document in documents {
            let Some(editors) = self.editors.get(&document.id) else {
                continue;
            };
            for editor in editors {
                let current = editor.read(cx).value().to_string();
                if current == document.text {
                    continue;
                }
                let Some((range, replacement)) = minimal_text_edit(&current, &document.text) else {
                    continue;
                };
                editor.update(cx, |state, cx| {
                    state.replace_text_in_range(Some(range), &replacement, window, cx);
                });
            }
        }
    }
}
pub(super) fn minimal_text_edit(
    current: &str,
    updated: &str,
) -> Option<(std::ops::Range<usize>, String)> {
    if current == updated {
        return None;
    }
    let mut prefix = current
        .bytes()
        .zip(updated.bytes())
        .take_while(|(left, right)| left == right)
        .count();
    while prefix > 0 && (!current.is_char_boundary(prefix) || !updated.is_char_boundary(prefix)) {
        prefix -= 1;
    }
    let mut current_end = current.len();
    let mut updated_end = updated.len();
    while current_end > prefix && updated_end > prefix {
        let Some((current_start, current_char)) = current[..current_end].char_indices().next_back()
        else {
            break;
        };
        let Some((updated_start, updated_char)) = updated[..updated_end].char_indices().next_back()
        else {
            break;
        };
        if current_char != updated_char {
            break;
        }
        current_end = current_start;
        updated_end = updated_start;
    }
    Some((prefix..current_end, updated[prefix..updated_end].to_owned()))
}

fn editor_language(language: Language) -> &'static str {
    match language {
        Language::Lucid => "lucid",
        Language::SystemVerilog | Language::SystemVerilogHeader => "verilog",
        Language::Python => "python",
        Language::Acf => "acf",
        Language::NativeConstraint(_) => "text",
        Language::Alp => "json",
    }
}

#[cfg(test)]
mod tests {
    use super::minimal_text_edit;

    #[test]
    fn minimal_editor_sync_edits_preserve_unicode_boundaries() {
        let current = "before 😀 after";
        let updated = "before 🚀 after";
        let (range, replacement) = minimal_text_edit(current, updated).unwrap();
        assert!(current.is_char_boundary(range.start));
        assert!(current.is_char_boundary(range.end));
        assert_eq!(
            format!(
                "{}{}{}",
                &current[..range.start],
                replacement,
                &current[range.end..]
            ),
            updated
        );

        let (range, replacement) = minimal_text_edit("same", "same text").unwrap();
        assert_eq!(range, 4..4);
        assert_eq!(replacement, " text");
    }
}
