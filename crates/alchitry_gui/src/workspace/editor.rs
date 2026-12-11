use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use crate::language::{
    WorkspaceLanguageProvider, highlighter_factory, matching_bracket_pair, show_document_handler,
};
use alchitry_diagnostics::{Diagnostic as ProjectDiagnostic, FileId, Severity};
use alchitry_project::Language;
use gpui_kit::{
    base::{
        TestSupportExt,
        input::{
            GutterDecoration, GutterDecorationCollection, LineDecoration, LineDecorationCollection,
            LineDecorationProvider, OverviewRulerDecoration, OverviewRulerDecorationCollection,
            OverviewRulerLane, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle,
            RopeExt as _, TextDecoration, TextDecorationCollection,
        },
    },
    component::{
        ActiveTheme, IconName, Sizable,
        button::{Button, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{Editor, EditorState, GutterStyle, InputEvent, TabSize, default_context_menu},
    },
    *,
};

use super::{
    SharedWorkspace, SmoothScrollEditor, SmoothScrollState, WorkspaceShell,
    actions::{SplitEditorRight, ToggleEditorLineWrap},
    symbol_hover::{PanelHoverProvider, SymbolHover},
};

pub(crate) struct EditorTabPanel {
    pub(crate) shared: SharedWorkspace,
    pub(crate) file: FileId,
    pub(crate) editor: Entity<EditorState>,
    language_id: &'static str,
    smooth_scroll: Rc<RefCell<SmoothScrollState>>,
    gutter_decorations: GutterDecorationCollection,
    overview_decorations: OverviewRulerDecorationCollection,
    line_decorations: LineDecorationCollection,
    pub(crate) diagnostic_text_decorations: TextDecorationCollection,
    bracket_decorations: RangeDecorationCollection,
    last_bracket_state: Option<(usize, u64, bool)>,
    pub(super) symbol_hover: Option<SymbolHover>,
    synced_revision: u64,
    shell: WeakEntity<WorkspaceShell>,
    tab_group: Option<WeakEntity<TabGroup>>,
    _subscription: Subscription,
    _cursor_observer: Subscription,
    #[cfg(test)]
    render_count: std::cell::Cell<usize>,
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
    #[cfg(test)]
    pub(crate) fn render_count(&self) -> usize {
        self.render_count.get()
    }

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
                .folding(true)
                .indent_guides(false)
                .soft_wrap(shared.editor_line_wrap.get())
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .default_value(document.text.clone())
        });
        let provider = Rc::new(WorkspaceLanguageProvider::new(shared.clone(), file));
        let show_document = show_document_handler(shared.clone(), shell.clone());
        let hover_provider = Rc::new(PanelHoverProvider {
            inner: provider.clone(),
            panel: cx.weak_entity(),
        });
        let (
            gutter_decorations,
            overview_decorations,
            line_decorations,
            diagnostic_text_decorations,
            bracket_decorations,
        ) = editor.update(cx, |state, cx| {
            state.set_highlighter_factory(highlighter_factory(), cx);
            state.set_highlighter(language, cx);
            state.lsp_mut().completion_provider = Some(provider.clone());
            state.lsp_mut().hover_provider = Some(hover_provider);
            state.lsp_mut().definition_provider = Some(provider);
            state.lsp_mut().show_document = Some(show_document);
            (
                state.create_gutter_decorations_collection(Vec::new(), cx),
                state.create_overview_ruler_decorations_collection(Vec::new(), cx),
                state.create_line_decorations_collection(
                    Rc::new(DiagnosticLineProvider {
                        line_severities: BTreeMap::new(),
                    }),
                    cx,
                ),
                state.create_decorations_collection(Vec::new(), cx),
                state.create_range_decorations_collection(Vec::new(), cx),
            )
        });
        let subscription = cx.subscribe(&editor, move |this, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.update_document(state.read(cx).value().to_string(), cx);
            }
        });
        let cursor_observer = cx.observe(&editor, move |this, _, cx| {
            this.update_bracket_highlights(cx);
        });
        let initial_revision = document.revision;
        let mut panel = Self {
            shared,
            file,
            editor,
            language_id: language,
            smooth_scroll: Rc::new(RefCell::new(SmoothScrollState::default())),
            gutter_decorations,
            overview_decorations,
            line_decorations,
            diagnostic_text_decorations,
            bracket_decorations,
            last_bracket_state: None,
            symbol_hover: None,
            synced_revision: initial_revision,
            shell,
            tab_group: None,
            _subscription: subscription,
            _cursor_observer: cursor_observer,
            #[cfg(test)]
            render_count: std::cell::Cell::new(0),
        };
        let initial_diagnostics = panel.shared.diagnostics.borrow().clone();
        panel.apply_diagnostics(&initial_diagnostics, cx);
        panel.update_bracket_highlights(cx);
        Some(panel)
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
        self.synced_revision = document.revision;
        self.dismiss_symbol_hover(cx);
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
        if document.revision == self.synced_revision {
            return;
        }
        self.synced_revision = document.revision;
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

    pub(crate) fn apply_diagnostics(&mut self, diagnostics: &[ProjectDiagnostic], cx: &mut App) {
        let mut file_diagnostics: Vec<&ProjectDiagnostic> = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.file == self.file)
            .collect();
        file_diagnostics.sort_by_key(|diagnostic| {
            (
                severity_rank(diagnostic.severity),
                diagnostic.range.start(),
                diagnostic.range.end(),
            )
        });
        let error_color = cx.theme().danger;
        let warning_color = cx.theme().warning;
        let info_color = cx.theme().info;

        let mut text_decorations = Vec::with_capacity(file_diagnostics.len());
        let mut gutter_marks = Vec::with_capacity(file_diagnostics.len());
        let mut overview_marks = Vec::with_capacity(file_diagnostics.len());
        let mut line_severities: BTreeMap<usize, Severity> = BTreeMap::new();

        self.editor.update(cx, |state, cx| {
            let text = state.text().clone();
            let text_len = text.len();
            if let Some(diagnostic_set) = state.diagnostics_mut() {
                diagnostic_set.clear();
            }
            for diagnostic in &file_diagnostics {
                let raw_start = (u32::from(diagnostic.range.start()) as usize).min(text_len);
                let mut raw_end = (u32::from(diagnostic.range.end()) as usize).min(text_len);
                if raw_end <= raw_start && raw_start < text_len {
                    raw_end = text
                        .slice(raw_start..)
                        .chars()
                        .next()
                        .map_or(raw_start, |ch| raw_start + ch.len_utf8())
                        .min(text_len);
                }
                let start_pos = text.offset_to_position(raw_start);
                let color = match diagnostic.severity {
                    Severity::Error => error_color,
                    Severity::Warning => warning_color,
                    Severity::Info => info_color,
                };
                if raw_end > raw_start {
                    text_decorations.push(TextDecoration::new(
                        raw_start..raw_end,
                        HighlightStyle {
                            color: Some(color),
                            ..Default::default()
                        },
                    ));
                }
                gutter_marks.push(GutterDecoration::new(raw_start..raw_end).with_color(color));
                overview_marks.push(
                    OverviewRulerDecoration::new(raw_start..raw_end)
                        .with_lane(OverviewRulerLane::Right)
                        .with_color(color),
                );
                let line = start_pos.line as usize;
                line_severities
                    .entry(line)
                    .and_modify(|existing| {
                        if severity_rank(diagnostic.severity) > severity_rank(*existing) {
                            *existing = diagnostic.severity;
                        }
                    })
                    .or_insert(diagnostic.severity);
            }
            cx.notify();
        });

        self.diagnostic_text_decorations.set(text_decorations, cx);
        self.gutter_decorations.set(gutter_marks, cx);
        self.overview_decorations.set(overview_marks, cx);
        if line_severities.is_empty() {
            self.line_decorations.clear(cx);
        } else {
            self.line_decorations
                .set_provider(Rc::new(DiagnosticLineProvider { line_severities }), cx);
        }
    }

    pub(crate) fn update_bracket_highlights(&mut self, cx: &mut App) {
        let revision = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .map(|document| document.revision)
            .unwrap_or_default();
        let (cursor, text) = {
            let state = self.editor.read(cx);
            (state.cursor(), state.value().to_string())
        };
        let is_dark = cx.theme().is_dark();
        if self.last_bracket_state == Some((cursor, revision, is_dark)) {
            return;
        }
        self.last_bracket_state = Some((cursor, revision, is_dark));
        let Some((left, right)) = matching_bracket_pair(self.language_id, &text, cursor) else {
            self.bracket_decorations.clear(cx);
            return;
        };
        let color = if is_dark {
            rgb(0xffffff).alpha(0.14).into()
        } else {
            rgb(0x000000).alpha(0.12).into()
        };
        self.bracket_decorations.set(
            vec![
                RangeDecoration::new(left)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(color),
                RangeDecoration::new(right)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(color),
            ],
            cx,
        );
    }

    pub(crate) fn format_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.shared.documents.borrow().get(self.file).cloned() else {
            return;
        };
        if document.read_only {
            *self.shared.status.borrow_mut() =
                "Read-only component files cannot be formatted.".to_owned();
            cx.notify();
            return;
        }
        let receiver = {
            let session_ref = self.shared.session.borrow();
            let Some(session) = session_ref.as_ref() else {
                return;
            };
            session.analysis.format(self.file, document.revision)
        };
        let expected_revision = document.revision;
        let expected_generation = self.shared.generation.get();
        let file = self.file;
        let editor = self.editor.clone();
        let shared = self.shared.clone();
        let shell = self.shell.clone();
        let panel = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                let result = match receiver.recv().await {
                    Ok(result) => result,
                    Err(_) => return,
                };
                let _ = cx.update(|window, cx| {
                    if shared.generation.get() != expected_generation {
                        return;
                    }
                    let current_revision =
                        shared.documents.borrow().get(file).map(|doc| doc.revision);
                    if current_revision != Some(expected_revision) {
                        return;
                    }
                    match result {
                        Ok(formatted) => {
                            let current = editor.read(cx).value().to_string();
                            if current != formatted {
                                editor.update(cx, |state, cx| {
                                    state.replace_all(formatted.clone(), window, cx);
                                });
                                let _ = panel.update(cx, |panel, cx| {
                                    panel.update_document(formatted, cx);
                                });
                            }
                            *shared.status.borrow_mut() = "Formatted document.".to_owned();
                        }
                        Err(error) => {
                            *shared.status.borrow_mut() = error;
                        }
                    }
                    let _ = shell.update(cx, |_, cx| cx.notify());
                });
            })
            .detach();
    }
}

fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Info => 1,
        Severity::Warning => 2,
        Severity::Error => 3,
    }
}

struct DiagnosticLineProvider {
    line_severities: BTreeMap<usize, Severity>,
}

impl LineDecorationProvider for DiagnosticLineProvider {
    fn line_decorations(&self, rows: std::ops::Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let error_bg = cx.theme().danger.alpha(0.08);
        let warning_bg = cx.theme().warning.alpha(0.08);
        let info_bg = cx.theme().info.alpha(0.06);
        self.line_severities
            .range(rows)
            .map(|(&row, &severity)| {
                let color = match severity {
                    Severity::Error => error_bg,
                    Severity::Warning => warning_bg,
                    Severity::Info => info_bg,
                };
                LineDecoration::new(row).with_background(color)
            })
            .collect()
    }
}

impl Render for EditorTabPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        self.render_count.set(self.render_count.get() + 1);
        self.synchronize_view(window, cx);
        self.update_bracket_highlights(cx);
        let read_only = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .is_some_and(|document| document.read_only);
        let entity_id = cx.entity_id().as_u64();
        let symbol_hover = self.render_symbol_hover(window, cx);
        let menu_editor = self.editor.downgrade();
        let line_wrap = self.shared.editor_line_wrap.clone();
        let mono_font_family = cx.theme().mono_font_family.clone();
        let mono_font_size = cx.theme().mono_font_size;
        div()
            .size_full()
            .font_family(mono_font_family)
            .text_size(mono_font_size)
            .child(SmoothScrollEditor::new(
                ("smooth-scroll-editor", entity_id),
                &self.editor,
                &self.smooth_scroll,
                Editor::new(&self.editor)
                    .gutter_style(GutterStyle::default().with_gap(px(11.)))
                    .aria_label("Source editor")
                    .size_full()
                    .bordered(false)
                    .rounded_none()
                    .readonly(read_only)
                    .context_menu(move |menu, _, cx| {
                        let menu = match menu_editor.upgrade() {
                            Some(editor) => default_context_menu(
                                menu,
                                editor.read(cx).context_menu_capabilities(),
                            )
                            .separator(),
                            None => menu,
                        };
                        menu.menu("Split", Box::new(SplitEditorRight))
                            .separator()
                            .menu_with_check(
                                "Wrap Lines",
                                line_wrap.get(),
                                Box::new(ToggleEditorLineWrap),
                            )
                    }),
            ))
            .children(symbol_hover)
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
