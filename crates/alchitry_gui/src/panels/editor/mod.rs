mod diagnostics;
mod formatting;
mod hover;
mod style;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

use alchitry_diagnostics::{Diagnostic as ProjectDiagnostic, FileId, Severity};
use alchitry_project::{FileRole, Language};
use alchitry_sim::TestStatus;
use gpui_kit::{
    base::{
        StyledExt, TestSupportExt,
        dock::PanelInfo,
        input::{
            GutterDecoration, GutterDecorationCollection, LineDecorationCollection,
            OverviewRulerDecoration, OverviewRulerDecorationCollection, OverviewRulerLane,
            RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, Replace,
            RopeExt as _, Search, TextDecoration, TextDecorationCollection,
        },
    },
    component::{
        ActiveTheme, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState, TabGroup},
        input::{Editor, EditorState, InputEvent, TabSize, default_context_menu},
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    language::{
        self, WorkspaceLanguageProvider, fuzzy_completion_highlights, highlighter_factory,
        matching_bracket_pair, show_document_handler,
    },
    panels::simulation::extract_python_test_functions,
    services::{document::ExternalFileState, jobs::SimulationJobConfig, settings::ScrollbarStyle},
    ui::{
        EditorChrome, EditorSearchBar, Minimap, MinimapState, SmoothEditorScroll,
        SmoothScrollEditor, SmoothScrollHandle, fading_tab_close_button,
        horizontal_only_scrollbar_renderer, tab_close_button,
    },
    workspace::{
        SharedWorkspace, WorkspaceShell,
        actions::{
            CreateModuleTestbench, CreateSystemVerilogTestbench, FormatDocument, SplitEditorRight,
            ToggleEditorLineWrap,
        },
        workflows::project::find_module_declaration,
    },
};

use diagnostics::{DiagnosticLineProvider, severity_band_color, severity_rank};
pub(crate) use formatting::minimal_text_edit;
use formatting::{
    editor_language, map_offset_across_edit, map_offset_across_format, word_at_offset,
};
use hover::{PanelHoverProvider, SymbolHover};
pub(crate) use style::{code_editor_style, code_gutter_style};

struct CachedMinimapMarkers {
    palette: (Hsla, Hsla, Hsla),
    markers: Rc<Vec<(usize, Hsla)>>,
}

pub(crate) struct EditorTabPanel {
    pub(crate) shared: SharedWorkspace,
    pub(crate) file: FileId,
    pub(crate) editor: Entity<EditorState>,
    pub(crate) search_bar: Entity<EditorSearchBar>,
    language_id: &'static str,
    smooth_scroll: SmoothEditorScroll,
    pub(crate) hover_scroll: SmoothScrollHandle,
    minimap_state: Rc<RefCell<MinimapState>>,
    last_scrollbar_style: Option<ScrollbarStyle>,
    cached_char_advance: Option<(SharedString, Pixels, f64)>,
    cached_markers: Option<CachedMinimapMarkers>,
    gutter_decorations: GutterDecorationCollection,
    overview_decorations: OverviewRulerDecorationCollection,
    overview_marks: Vec<OverviewRulerDecoration>,
    can_scroll: Rc<Cell<bool>>,
    overview_shown: bool,
    line_decorations: LineDecorationCollection,
    line_severities: Rc<RefCell<BTreeMap<usize, Severity>>>,
    pub(crate) diagnostic_text_decorations: TextDecorationCollection,
    bracket_decorations: RangeDecorationCollection,
    last_bracket_state: Option<(usize, u64, bool)>,
    pub(crate) symbol_hover: Option<SymbolHover>,
    synced_revision: u64,
    shell: WeakEntity<WorkspaceShell>,
    tab_group: Option<WeakEntity<TabGroup>>,
    /// Set by the dock tab renderer when the cursor enters or leaves the
    /// whole tab, so the close button fades in and out with the tab's hover
    /// highlight rather than only with the title text.
    pub(crate) title_hovered: Rc<Cell<bool>>,
    _subscription: Subscription,
    _cursor_observer: Subscription,
    _focus_out_subscription: Subscription,
    #[cfg(test)]
    render_count: std::cell::Cell<usize>,
}

impl EventEmitter<PanelEvent> for EditorTabPanel {}
impl EventEmitter<DocumentChanged> for EditorTabPanel {}
impl EventEmitter<DocumentFocusLost> for EditorTabPanel {}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DocumentChanged {
    pub(crate) file: FileId,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DocumentFocusLost {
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

    fn dump(&self, _: &App) -> PanelState {
        let mut state = PanelState::new(self.panel_name());
        if let Some(document) = self.shared.documents.borrow().get(self.file) {
            state.info = PanelInfo::panel(serde_json::json!({"path": document.path}));
        }
        state
    }
}

impl Panel for EditorTabPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (label, dirty, external_modified) = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .map(|document| {
                let name = document
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                (
                    name,
                    document.dirty,
                    document.external_state == ExternalFileState::ModifiedOnDisk,
                )
            })
            .unwrap_or_else(|| ("Untitled".to_owned(), false, false));
        let entity_id = cx.entity_id();
        let hovered = self.title_hovered.clone();
        // The close button stays faded out unless its tab is active or hovered.
        let active = self
            .shared
            .active_file
            .borrow()
            .is_some_and(|active| active == self.file);
        let close_visible = active || hovered.get();
        let theme = cx.theme();
        let label_el = div()
            .id(format!("editor-tab-label-{}", self.file.0))
            .test_support()
            .flex()
            .items_center()
            .gap_1p5()
            .child(label)
            .when(dirty, |this| {
                this.child(
                    div()
                        .id(format!("editor-tab-dirty-{}", self.file.0))
                        .test_support()
                        .w(px(6.))
                        .h(px(6.))
                        .rounded_full()
                        .flex_none()
                        .bg(theme.primary),
                )
            })
            .when(!dirty && external_modified, |this| {
                this.child(
                    div()
                        .id(format!("editor-tab-external-change-{}", self.file.0))
                        .test_support()
                        .w(px(6.))
                        .h(px(6.))
                        .rounded_full()
                        .flex_none()
                        .bg(theme.warning),
                )
            });
        div()
            .id(format!("editor-tab-{}", self.file.0))
            .flex()
            .items_center()
            .gap(rems(0.5))
            .test_support()
            .child(label_el)
            .child(fading_tab_close_button(
                ("tab-close-fade", entity_id.as_u64()),
                close_visible,
                tab_close_button(("close-tab", entity_id.as_u64()), cx).on_click(cx.listener(
                    move |this, _, window, cx| {
                        cx.stop_propagation();
                        let shell = this.shell.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.close_editor_panel(entity_id, window, cx);
                            });
                        });
                    },
                )),
            ))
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

    #[cfg(test)]
    pub(crate) fn overview_marks_shown(&self) -> bool {
        self.overview_shown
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
                .searchable(false)
                .line_number(true)
                .folding(true)
                .indent_guides(true)
                .soft_wrap(shared.editor_line_wrap.get())
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .default_value(document.text.clone())
        });
        let search_bar = EditorSearchBar::new(&editor, window, cx);
        let provider = Rc::new(WorkspaceLanguageProvider::new(shared.clone(), file));
        let show_document = show_document_handler(shared.clone(), shell.clone());
        let hover_provider = Rc::new(PanelHoverProvider {
            inner: provider.clone(),
            panel: cx.weak_entity(),
        });
        let line_severities = Rc::new(RefCell::new(BTreeMap::new()));
        let can_scroll = Rc::new(Cell::new(false));
        let (
            gutter_decorations,
            overview_decorations,
            line_decorations,
            diagnostic_text_decorations,
            bracket_decorations,
        ) = editor.update(cx, |state, cx| {
            state.set_highlighter_factory(highlighter_factory(), cx);
            state.set_highlighter(language, cx);
            state
                .lsp_mut()
                .set_completion_highlighter(Rc::new(fuzzy_completion_highlights));
            state.lsp_mut().completion_provider = Some(provider.clone());
            state.lsp_mut().hover_provider = Some(hover_provider);
            state.lsp_mut().definition_provider = Some(provider);
            state.lsp_mut().show_document = Some(show_document);
            (
                state.create_gutter_decorations_collection(Vec::new(), cx),
                state.create_overview_ruler_decorations_collection(Vec::new(), cx),
                state.create_line_decorations_collection(
                    Rc::new(DiagnosticLineProvider {
                        line_severities: line_severities.clone(),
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
        let editor_focus_handle = editor.focus_handle(cx);
        let focus_out_subscription =
            cx.on_focus_out(&editor_focus_handle, window, |this, _, _, cx| {
                cx.emit(DocumentFocusLost { file: this.file })
            });
        let initial_revision = document.revision;
        let smooth_scroll = SmoothEditorScroll::new(&editor);
        let mut panel = Self {
            shared,
            file,
            editor,
            search_bar,
            language_id: language,
            smooth_scroll,
            hover_scroll: SmoothScrollHandle::default(),
            minimap_state: Rc::new(RefCell::new(MinimapState::default())),
            last_scrollbar_style: None,
            cached_char_advance: None,
            cached_markers: None,
            gutter_decorations,
            overview_decorations,
            overview_marks: Vec::new(),
            can_scroll,
            overview_shown: false,
            line_decorations,
            line_severities,
            diagnostic_text_decorations,
            bracket_decorations,
            last_bracket_state: None,
            symbol_hover: None,
            synced_revision: initial_revision,
            shell,
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            _subscription: subscription,
            _cursor_observer: cursor_observer,
            _focus_out_subscription: focus_out_subscription,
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
        let updated = {
            let documents = self.shared.documents.borrow();
            let Some(document) = documents.get(self.file) else {
                return;
            };
            if document.revision == self.synced_revision {
                return;
            }
            (document.revision, document.text.clone())
        };
        let (revision, updated_text) = updated;
        self.synced_revision = revision;
        let current = self.editor.read(cx).value().to_string();
        if current == updated_text {
            return;
        }
        let Some((range, replacement)) = minimal_text_edit(&current, &updated_text) else {
            return;
        };
        self.editor.update(cx, |state, cx| {
            let old_cursor = state.cursor();
            let old_selection = state.selected_range();
            let selection_reversed =
                old_selection.start != old_selection.end && old_cursor == old_selection.start;
            let old_scroll_y = state.scroll_y_f64();
            let old_line = current[..old_cursor.min(current.len())]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count();
            let line_height = f64::from(f32::from(
                state.line_height().unwrap_or_else(|| window.line_height()),
            ));

            let rope = state.text();
            let range_utf16 =
                rope.offset_to_offset_utf16(range.start)..rope.offset_to_offset_utf16(range.end);
            state.replace_text_in_range(Some(range_utf16), &replacement, window, cx);

            let mapped_cursor =
                map_offset_across_edit(&range, replacement.len(), &updated_text, old_cursor);
            let mapped_start = map_offset_across_edit(
                &range,
                replacement.len(),
                &updated_text,
                old_selection.start,
            );
            let mapped_end =
                map_offset_across_edit(&range, replacement.len(), &updated_text, old_selection.end);
            let mapped_range = mapped_start.min(mapped_end)..mapped_start.max(mapped_end);
            state.set_selected_range_with_direction(mapped_range, selection_reversed, cx);
            let new_line = state.text().offset_to_position(mapped_cursor).line as f64;
            let next_scroll_y =
                (old_scroll_y - (new_line - old_line as f64) * line_height).min(0.0);
            state.set_scroll_y_f64(next_scroll_y, cx);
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
                if raw_end > raw_start
                    && !(diagnostic.severity == Severity::Info && diagnostic.range.is_empty())
                {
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
        self.overview_marks = overview_marks;
        self.sync_overview_ruler(cx);
        *self.line_severities.borrow_mut() = line_severities.clone();
        self.cached_markers = None;
        if line_severities.is_empty() {
            self.line_decorations.clear(cx);
        } else {
            self.line_decorations.set_provider(
                Rc::new(DiagnosticLineProvider {
                    line_severities: self.line_severities.clone(),
                }),
                cx,
            );
        }
    }

    pub(crate) fn sync_overview_ruler(&mut self, cx: &mut App) {
        if self.shared.editor_scrollbar.get() == ScrollbarStyle::Minimal
            && self.can_scroll.get()
            && !self.overview_marks.is_empty()
        {
            self.overview_decorations
                .set(self.overview_marks.clone(), cx);
            self.overview_shown = true;
        } else {
            self.overview_decorations.clear(cx);
            self.overview_shown = false;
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
        let cursor = self.editor.read(cx).cursor();
        let is_dark = cx.theme().is_dark();
        if self.last_bracket_state == Some((cursor, revision, is_dark)) {
            return;
        }
        self.last_bracket_state = Some((cursor, revision, is_dark));
        let touches_bracket = {
            let state = self.editor.read(cx);
            let rope = state.text();
            let len = rope.len();
            let win_start = cursor.saturating_sub(1).min(len);
            let win_end = (cursor + 2).min(len);
            let mut slice_start = win_start;
            while slice_start > 0 && !rope.is_char_boundary(slice_start) {
                slice_start -= 1;
            }
            let mut slice_end = win_end;
            while slice_end < len && !rope.is_char_boundary(slice_end) {
                slice_end += 1;
            }
            let window_text = rope.slice(slice_start..slice_end).to_string();
            language::cursor_touches_bracket(
                self.language_id,
                &window_text,
                cursor.saturating_sub(slice_start),
            )
        };
        if !touches_bracket {
            self.bracket_decorations.clear(cx);
            return;
        }
        let text = self.editor.read(cx).value().to_string();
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
        let (old_text, old_selection, old_cursor, old_scroll_y, old_line, line_height) = {
            let state = editor.read(cx);
            let old_text = state.value().to_string();
            let old_cursor = state.cursor();
            (
                old_text.clone(),
                state.selected_range(),
                old_cursor,
                state.scroll_y_f64(),
                old_text[..old_cursor]
                    .bytes()
                    .filter(|byte| *byte == b'\n')
                    .count(),
                f64::from(f32::from(
                    state.line_height().unwrap_or_else(|| window.line_height()),
                )),
            )
        };
        let selection_reversed =
            old_selection.start != old_selection.end && old_cursor == old_selection.start;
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
                                let mapped_cursor =
                                    map_offset_across_format(&old_text, &formatted, old_cursor);
                                let mapped_start = map_offset_across_format(
                                    &old_text,
                                    &formatted,
                                    old_selection.start,
                                );
                                let mapped_end = map_offset_across_format(
                                    &old_text,
                                    &formatted,
                                    old_selection.end,
                                );
                                let mapped_range =
                                    mapped_start.min(mapped_end)..mapped_start.max(mapped_end);
                                editor.update(cx, |state, cx| {
                                    state.replace_all(formatted.clone(), window, cx);
                                    state.set_selected_range_with_direction(
                                        mapped_range,
                                        selection_reversed,
                                        cx,
                                    );
                                    let new_line =
                                        state.text().offset_to_position(mapped_cursor).line as f64;
                                    state.set_scroll_y_f64(
                                        old_scroll_y - (new_line - old_line as f64) * line_height,
                                        cx,
                                    );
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

impl Render for EditorTabPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        self.render_count.set(self.render_count.get() + 1);
        self.synchronize_view(window, cx);
        self.update_bracket_highlights(cx);
        let scrollbar_style = self.shared.editor_scrollbar.get();
        if self.last_scrollbar_style != Some(scrollbar_style) {
            self.last_scrollbar_style = Some(scrollbar_style);
            let scrollbar_renderer = (scrollbar_style == ScrollbarStyle::Minimap)
                .then(horizontal_only_scrollbar_renderer);
            self.editor.update(cx, |state, _| {
                state.set_scrollbar_renderer(scrollbar_renderer)
            });
        }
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
        let editor_background = cx
            .theme()
            .highlight_theme
            .style
            .editor_background
            .unwrap_or(cx.theme().background);
        let (minimap, minimap_width) = if scrollbar_style == ScrollbarStyle::Minimap {
            let revision = self
                .shared
                .documents
                .borrow()
                .get(self.file)
                .map_or(self.synced_revision, |document| document.revision);
            let foreground = cx.theme().foreground;
            let language_id = self.language_id;
            let source =
                self.minimap_state
                    .borrow_mut()
                    .ensure_source(revision, foreground, || {
                        let text = self.editor.read(cx).value().to_string();
                        let spans = language::highlight_code_block(language_id, &text)
                            .into_iter()
                            .map(|(range, style)| (range, style.color.unwrap_or(foreground)))
                            .collect::<Vec<_>>();
                        (text, spans)
                    });
            let char_advance = match &self.cached_char_advance {
                Some((family, size, advance))
                    if *family == mono_font_family && *size == mono_font_size =>
                {
                    *advance
                }
                _ => {
                    let text_system = window.text_system();
                    let font_id = text_system.resolve_font(&font(mono_font_family.clone()));
                    let advance = f64::from(f32::from(text_system.layout_width(
                        font_id,
                        mono_font_size,
                        '0',
                    )));
                    self.cached_char_advance =
                        Some((mono_font_family.clone(), mono_font_size, advance));
                    advance
                }
            };
            let theme = cx.theme();
            let marker_palette = (theme.danger, theme.warning, theme.info);
            let markers = match &self.cached_markers {
                Some(cached) if cached.palette == marker_palette => cached.markers.clone(),
                _ => {
                    let built = Rc::new(
                        self.line_severities
                            .borrow()
                            .iter()
                            .map(|(&line, &severity)| {
                                let color = match severity {
                                    Severity::Error => marker_palette.0,
                                    Severity::Warning => marker_palette.1,
                                    Severity::Info => marker_palette.2,
                                };
                                (line, color)
                            })
                            .collect::<Vec<_>>(),
                    );
                    self.cached_markers = Some(CachedMinimapMarkers {
                        palette: marker_palette,
                        markers: built.clone(),
                    });
                    built
                }
            };
            let panel = cx.weak_entity();
            let on_hover_change = Rc::new(move |cx: &mut App| {
                let _ = panel.update(cx, |_, cx| cx.notify());
            });
            let minimap = Minimap::new(
                ("editor-minimap", entity_id),
                &self.smooth_scroll,
                source,
                char_advance,
                markers,
                editor_background,
                cx.theme().muted.alpha(0.28),
                cx.theme().muted_foreground.alpha(0.25),
                cx.theme().muted_foreground.alpha(0.25),
                &self.minimap_state,
                on_hover_change,
            );
            (Some(minimap), Some(Minimap::element_width()))
        } else {
            (None, None)
        };
        let line_severities = self.line_severities.clone();
        let can_scroll = self.can_scroll.clone();
        let shared_for_context_menu = self.shared.clone();
        let file = self.file;
        let panel = cx.weak_entity();
        let editor_for_bands = self.editor.clone();
        let editor_view = SmoothScrollEditor::new(
            ("smooth-scroll-inner", entity_id),
            &self.smooth_scroll,
            Editor::new(&self.editor)
                .gutter_style(code_gutter_style(cx))
                .aria_label("Source editor")
                .size_full()
                .bordered(false)
                .rounded_none()
                .appearance(false)
                .readonly(read_only)
                .context_menu(move |menu, _, cx| {
                    let is_testbench = shared_for_context_menu
                        .documents
                        .borrow()
                        .get(file)
                        .is_some_and(|doc| doc.role == FileRole::Test);
                    let module = (!is_testbench)
                        .then(|| {
                            menu_editor.upgrade().and_then(|editor| {
                                let editor = editor.read(cx);
                                let text = editor.value().to_string();
                                let offset = editor
                                    .context_menu_offset()
                                    .unwrap_or_else(|| editor.cursor());
                                word_at_offset(&text, offset).map(str::to_owned)
                            })
                        })
                        .flatten()
                        .filter(|name| {
                            find_module_declaration(&shared_for_context_menu, name).is_some()
                        });
                    let menu = match menu_editor.upgrade() {
                        Some(editor) => {
                            default_context_menu(menu, editor.read(cx).context_menu_capabilities())
                                .separator()
                        }
                        None => menu,
                    };
                    let menu = if read_only {
                        menu
                    } else {
                        menu.menu("Format Code", Box::new(FormatDocument))
                    };
                    let menu = if let Some(module) = module {
                        menu.menu(
                            format!("Create Python Testbench for {module}…"),
                            Box::new(CreateModuleTestbench {
                                module: module.clone().into(),
                            }),
                        )
                        .menu(
                            format!("Create SystemVerilog Testbench for {module}…"),
                            Box::new(CreateSystemVerilogTestbench {
                                module: module.into(),
                            }),
                        )
                    } else {
                        menu
                    };
                    menu.menu("Split", Box::new(SplitEditorRight))
                        .separator()
                        .menu_with_check(
                            "Wrap Lines",
                            line_wrap.get(),
                            Box::new(ToggleEditorLineWrap),
                        )
                }),
        );
        let editor_view = EditorChrome::new(&self.editor, &self.smooth_scroll, editor_view)
            .editor_style(Rc::new(code_editor_style))
            .on_scrollability(Rc::new(move |scrollable, window, cx| {
                if can_scroll.replace(scrollable) == scrollable {
                    return;
                }
                let panel = panel.clone();
                window.defer(cx, move |_, cx| {
                    let _ = panel.update(cx, |panel, cx| panel.sync_overview_ruler(cx));
                });
            }))
            .line_bands(Rc::new(move |cx| {
                let theme = cx.theme();
                let diagnostic_colors = (
                    theme.danger.alpha(0.08),
                    theme.warning.alpha(0.08),
                    theme.info.alpha(0.06),
                );
                let mut bands = line_severities
                    .borrow()
                    .iter()
                    .map(|(&row, &severity)| {
                        (
                            row,
                            severity_band_color(
                                severity,
                                diagnostic_colors.0,
                                diagnostic_colors.1,
                                diagnostic_colors.2,
                            ),
                        )
                    })
                    .collect::<Vec<_>>();
                if let Some(color) = theme.highlight_theme.style.editor_active_line {
                    let state = editor_for_bands.read(cx);
                    let row = state.text().offset_to_position(state.cursor()).line as usize;
                    bands.push((row, color));
                }
                bands
            }));
        let mut editor_row = div()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(div().flex_1().h_full().child(editor_view));
        if let (Some(minimap), Some(width)) = (minimap, minimap_width) {
            editor_row = editor_row.child(
                div()
                    .id("editor-minimap")
                    .test_support()
                    .w(width)
                    .flex_none()
                    .h_full()
                    .child(minimap),
            );
        }
        let external_banner = self.render_external_change_banner(cx);
        let testbench_bar = self.render_testbench_bar(cx);
        div()
            .id(("smooth-scroll-editor", entity_id))
            .test_support()
            .flex()
            .flex_col()
            .size_full()
            .bg(editor_background)
            .font_family(mono_font_family)
            .text_size(mono_font_size)
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                this.search_bar
                    .update(cx, |bar, cx| bar.open(false, window, cx));
            }))
            .on_action(cx.listener(|this, _: &Replace, window, cx| {
                this.search_bar
                    .update(cx, |bar, cx| bar.open(true, window, cx));
            }))
            .children(external_banner)
            .children(testbench_bar)
            .child(self.search_bar.clone())
            .child(editor_row)
            .children(symbol_hover)
    }
}

impl EditorTabPanel {
    fn render_external_change_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let file_name = {
            let docs = self.shared.documents.borrow();
            let doc = docs.get(self.file)?;
            if doc.external_state != ExternalFileState::DeletedOnDisk {
                return None;
            }
            doc.path
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
                .unwrap_or_else(|| doc.path.display().to_string())
        };

        let theme = cx.theme().clone();
        let file = self.file;
        let panel_entity_id = cx.entity_id();
        let secondary_variant = ButtonCustomVariant::new(cx)
            .color(theme.muted.alpha(0.55))
            .foreground(theme.foreground)
            .hover(theme.muted)
            .hover_foreground(theme.foreground)
            .active(theme.border);

        let shell_keep = self.shell.clone();
        let shell_close = self.shell.clone();
        let keep_btn = Button::new(SharedString::from(format!(
            "editor-banner-keep-deleted-{}",
            file.0
        )))
        .primary()
        .small()
        .label("Keep in Editor")
        .on_click(move |_, window, cx| {
            let shell = shell_keep.clone();
            window.defer(cx, move |_, cx| {
                let _ = shell.update(cx, |shell, cx| {
                    shell.keep_deleted_file_in_editor(file, cx);
                });
            });
        });
        let close_btn = Button::new(SharedString::from(format!(
            "editor-banner-close-tab-{}",
            file.0
        )))
        .custom(secondary_variant)
        .small()
        .label("Remove from Project")
        .on_click(move |_, window, cx| {
            let shell = shell_close.clone();
            window.defer(cx, move |window, cx| {
                let _ = shell.update(cx, |shell, cx| {
                    shell.close_deleted_file_tab(panel_entity_id, window, cx);
                });
            });
        });
        let accent = theme.danger;
        let message = format!("{file_name} was deleted on disk.");

        Some(
            div()
                .id(format!("editor-external-banner-{}", file.0))
                .test_support()
                .flex_none()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .border_b_1()
                .border_color(accent.alpha(0.35))
                .bg(accent.alpha(0.12))
                .font_family(theme.font_family.clone())
                .text_sm()
                .text_color(theme.foreground)
                .child(
                    div()
                        .w(px(7.))
                        .h(px(7.))
                        .rounded_full()
                        .flex_none()
                        .bg(accent),
                )
                .child(div().flex_1().min_w_0().child(message))
                .child(keep_btn)
                .child(close_btn)
                .into_any_element(),
        )
    }

    fn render_testbench_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (path, language, text) = {
            let docs = self.shared.documents.borrow();
            let doc = docs.get(self.file)?;
            if doc.role != FileRole::Test
                || !matches!(doc.language, Language::Python | Language::SystemVerilog)
            {
                return None;
            }
            (doc.path.clone(), doc.language, doc.text.clone())
        };
        let py_tests = if language == Language::Python {
            extract_python_test_functions(&text)
        } else {
            Vec::new()
        };
        let sim = self.shared.simulation.borrow();
        let file_status = sim.file_status(&path);
        let has_results = !sim.tests.is_empty();
        let preferred_sim = sim.preferred_simulator;
        drop(sim);

        let theme = cx.theme().clone();
        let path_for_file = path.clone();
        let shell_for_file = self.shell.clone();

        let status_badge = file_status.map(|status| {
            let (label, color) = match status {
                TestStatus::Passed | TestStatus::ExpectedFailure => ("Passed", theme.success),
                TestStatus::Failed => ("Failed", theme.danger),
                TestStatus::Errored => ("Errored", theme.danger),
                TestStatus::Skipped => ("Skipped", theme.muted_foreground),
            };
            div()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(color.alpha(0.14))
                .text_color(color)
                .text_sm()
                .font_semibold()
                .child(label)
        });

        let test_buttons: Vec<AnyElement> = py_tests
            .into_iter()
            .take(6)
            .enumerate()
            .map(|(idx, (test_name, _))| {
                let path_for_test = path.clone();
                let test_for_click = test_name.clone();
                let shell = self.shell.clone();
                Button::new(("editor-run-single-test", idx))
                    .custom(
                        ButtonCustomVariant::new(cx)
                            .color(theme.muted.alpha(0.55))
                            .foreground(theme.foreground)
                            .hover(theme.muted)
                            .hover_foreground(theme.foreground)
                            .active(theme.border),
                    )
                    .small()
                    .label(format!("▶ {test_name}"))
                    .on_click(move |_, window, cx| {
                        let path = path_for_test.clone();
                        let name = test_for_click.clone();
                        let shell = shell.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.start_simulation_with_config(
                                    SimulationJobConfig::for_test(path, name)
                                        .with_simulator(preferred_sim),
                                    window,
                                    cx,
                                );
                            });
                        });
                    })
                    .into_any_element()
            })
            .collect();

        let shell_for_results = self.shell.clone();
        Some(
            div()
                .id("editor-testbench-bar")
                .test_support()
                .flex_none()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .py_1()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.title_bar)
                .font_family(theme.font_family.clone())
                .child(
                    Button::new("editor-run-testbench-file")
                        .primary()
                        .small()
                        .label("▶ Run File")
                        .on_click(move |_, window, cx| {
                            let path = path_for_file.clone();
                            let shell = shell_for_file.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = shell.update(cx, |shell, cx| {
                                    shell.start_simulation_with_config(
                                        SimulationJobConfig::for_file(path)
                                            .with_simulator(preferred_sim),
                                        window,
                                        cx,
                                    );
                                });
                            });
                        }),
                )
                .children(test_buttons)
                .children(status_badge)
                .when(has_results, |this| {
                    this.child(
                        Button::new("editor-view-sim-results")
                            .custom(
                                ButtonCustomVariant::new(cx)
                                    .color(theme.muted.alpha(0.45))
                                    .foreground(theme.foreground)
                                    .hover(theme.muted)
                                    .hover_foreground(theme.foreground)
                                    .active(theme.border),
                            )
                            .small()
                            .label("View Results")
                            .on_click(move |_, window, cx| {
                                let shell = shell_for_results.clone();
                                window.defer(cx, move |window, cx| {
                                    let _ = shell.update(cx, |shell, cx| {
                                        shell.open_simulation_panel(window, cx);
                                    });
                                });
                            }),
                    )
                })
                .into_any_element(),
        )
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
