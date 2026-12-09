use std::{cell::RefCell, rc::Rc};

use crate::language::{WorkspaceLanguageProvider, highlighter_factory, show_document_handler};
use alchitry_diagnostics::FileId;
use alchitry_project::Language;
use gpui_kit::{
    base::TestSupportExt,
    component::{
        ActiveTheme, IconName, Sizable,
        button::{Button, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{Editor, EditorState, InputEvent, TabSize},
    },
    *,
};

use super::{SharedWorkspace, SmoothScrollEditor, SmoothScrollState, WorkspaceShell};

pub(crate) struct EditorTabPanel {
    pub(crate) shared: SharedWorkspace,
    pub(crate) file: FileId,
    pub(crate) editor: Entity<EditorState>,
    smooth_scroll: Rc<RefCell<SmoothScrollState>>,
    shell: WeakEntity<WorkspaceShell>,
    tab_group: Option<WeakEntity<TabGroup>>,
    _subscription: Subscription,
}

impl EventEmitter<PanelEvent> for EditorTabPanel {}
impl EventEmitter<DocumentChanged> for EditorTabPanel {}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DocumentChanged {
    pub(crate) file: FileId,
}

impl Focusable for EditorTabPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl BasePanel for EditorTabPanel {
    fn panel_name(&self) -> &'static str {
        "EditorTabPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }

    fn set_active(&mut self, active: bool, _: &mut Window, _: &mut Context<Self>) {
        if active {
            *self.shared.active_file.borrow_mut() = Some(self.file);
        }
    }

    fn on_added_to(&mut self, group: WeakEntity<TabGroup>, _: &mut Window, _: &mut Context<Self>) {
        self.tab_group = Some(group);
    }
}

impl Panel for EditorTabPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .map(|document| {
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
            .unwrap_or_else(|| "Untitled".to_owned());
        let entity_id = cx.entity_id();
        div()
            .id(format!("editor-tab-{}", self.file.0))
            .flex()
            .items_center()
            .gap_1()
            .test_support()
            .child(label)
            .child(
                Button::new(("close-tab", entity_id.as_u64()))
                    .icon(IconName::Close)
                    .xsmall()
                    .ghost()
                    .tab_stop(false)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        let shell = this.shell.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.close_editor_panel(entity_id, window, cx);
                            });
                        });
                    })),
            )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl EditorTabPanel {
    pub(crate) fn create(
        shared: SharedWorkspace,
        file: FileId,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        shared.documents.borrow().get(file)?;
        Some(cx.new(|cx| {
            Self::new(shared, file, shell, window, cx).expect("document checked before creation")
        }))
    }

    pub(crate) fn new(
        shared: SharedWorkspace,
        file: FileId,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Self> {
        let document = shared.documents.borrow().get(file)?.clone();
        let language = editor_language(document.language);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .folding(false)
                .indent_guides(false)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .default_value(document.text.clone())
        });
        let provider = Rc::new(WorkspaceLanguageProvider::new(shared.clone(), file));
        let show_document = show_document_handler(shared.clone(), shell.clone());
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
                this.update_document(state.read(cx).value().to_string(), cx);
            }
        });
        Some(Self {
            shared,
            file,
            editor,
            smooth_scroll: Rc::new(RefCell::new(SmoothScrollState::default())),
            shell,
            tab_group: None,
            _subscription: subscription,
        })
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = &self.tab_group {
            let _ = group.update(cx, |_, cx| cx.notify());
        }
    }

    fn update_document(&mut self, text: String, cx: &mut Context<Self>) {
        if !self
            .shared
            .documents
            .borrow_mut()
            .update_text(self.file, text.clone())
        {
            return;
        }
        let Some(document) = self.shared.documents.borrow().get(self.file).cloned() else {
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
        self.notify_tab_group(cx);
        cx.emit(DocumentChanged { file: self.file });
        cx.notify();
    }

    pub(crate) fn synchronize_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.shared.documents.borrow().get(self.file).cloned() else {
            return;
        };
        let current = self.editor.read(cx).value().to_string();
        if current == document.text {
            return;
        }
        let Some((range, replacement)) = minimal_text_edit(&current, &document.text) else {
            return;
        };
        self.editor.update(cx, |state, cx| {
            state.replace_text_in_range(Some(range), &replacement, window, cx);
        });
    }
}

impl Render for EditorTabPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.synchronize_view(window, cx);
        let read_only = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .is_some_and(|document| document.read_only);
        let entity_id = cx.entity_id().as_u64();
        div()
            .size_full()
            .font_family("JetBrains Mono")
            .text_size(px(13.))
            .child(SmoothScrollEditor::new(
                ("smooth-scroll-editor", entity_id),
                &self.editor,
                &self.smooth_scroll,
                Editor::new(&self.editor)
                    .aria_label("Source editor")
                    .size_full()
                    .readonly(read_only),
            ))
    }
}

pub(crate) struct EmptyEditorPanel {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) shared: SharedWorkspace,
}

impl EventEmitter<PanelEvent> for EmptyEditorPanel {}

impl Focusable for EmptyEditorPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for EmptyEditorPanel {
    fn panel_name(&self) -> &'static str {
        "EmptyEditorPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for EmptyEditorPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "No File Open"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for EmptyEditorPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message = if self.shared.session.borrow().is_some() {
            "Select a project file to open it."
        } else {
            "Open or create a project, then select a source file."
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(message)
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
