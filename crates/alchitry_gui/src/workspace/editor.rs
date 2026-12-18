use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

use crate::language::{
    WorkspaceLanguageProvider, fuzzy_completion_highlights, highlighter_factory,
    matching_bracket_pair, show_document_handler,
};
use crate::{language, settings::ScrollbarStyle};
use alchitry_diagnostics::{Diagnostic as ProjectDiagnostic, FileId, Severity};
use alchitry_project::Language;
use gpui_kit::{
    base::{
        Scrollbar, ScrollbarAxis, TestSupportExt,
        dock::PanelInfo,
        input::{
            EditorScrollbarContext, EditorScrollbarRenderer, GutterDecoration,
            GutterDecorationCollection, InputEditorStyle, LineDecoration, LineDecorationCollection,
            LineDecorationProvider, OverviewRulerDecoration, OverviewRulerDecorationCollection,
            OverviewRulerLane, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle,
            RopeExt as _, TextDecoration, TextDecorationCollection,
        },
    },
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState, TabGroup},
        input::{Editor, EditorState, GutterStyle, InputEvent, TabSize, default_context_menu},
    },
    *,
};

use super::{
    EditorChrome, SharedWorkspace, SmoothEditorScroll, SmoothScrollEditor, SmoothScrollHandle,
    WorkspaceShell,
    actions::{CreateModuleTestbench, FormatDocument, SplitEditorRight, ToggleEditorLineWrap},
    minimap::{Minimap, MinimapState},
    project_workflows::find_module_declaration,
    symbol_hover::{PanelHoverProvider, SymbolHover},
};

pub(crate) struct EditorTabPanel {
    pub(crate) shared: SharedWorkspace,
    pub(crate) file: FileId,
    pub(crate) editor: Entity<EditorState>,
    language_id: &'static str,
    smooth_scroll: SmoothEditorScroll,
    pub(crate) hover_scroll: SmoothScrollHandle,
    minimap_state: Rc<RefCell<MinimapState>>,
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
    pub(super) symbol_hover: Option<SymbolHover>,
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
        let theme = cx.theme();
        let foreground = theme.tab_foreground;
        let hover_foreground = theme.foreground;
        let hover = theme.foreground.alpha(0.1);
        let pressed = theme.foreground.alpha(0.2);
        let label = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .map(|document| {
                document
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            })
            .unwrap_or_else(|| "Untitled".to_owned());
        let entity_id = cx.entity_id();
        let hovered = self.title_hovered.clone();
        // The close button stays faded out unless its tab is active or hovered.
        let active = self
            .shared
            .active_file
            .borrow()
            .is_some_and(|active| active == self.file);
        let close_opacity = if active || hovered.get() { 1.0 } else { 0.0 };
        div()
            .id(format!("editor-tab-{}", self.file.0))
            .flex()
            .items_center()
            // The close button pulls into the dock tab's 0.75rem padding by
            // 0.25rem, so it sits 0.5rem from both the label and the tab's
            // right edge.
            .gap(rems(0.5))
            .test_support()
            .child(
                div()
                    .id(format!("editor-tab-label-{}", self.file.0))
                    .test_support()
                    .child(label),
            )
            .child(
                div()
                    .mr(-rems(0.25))
                    .with_spring(
                        ("tab-close-fade", entity_id.as_u64()),
                        // Twice as fast as a 300/36 spring (stiffness scales with
                        // frequency squared) and still slightly overdamped so the
                        // fade never overshoots its target opacity in either
                        // direction.
                        SpringAnimation::new(SpringConfig::new(1200., 72., 1.)).to(close_opacity),
                        move |close_button, opacity| close_button.opacity(opacity),
                    )
                    .child(
                        Button::new(("close-tab", entity_id.as_u64()))
                            .icon(IconName::Close)
                            .xsmall()
                            .custom(
                                ButtonCustomVariant::new(cx)
                                    .foreground(hover_foreground)
                                    .hover_foreground(hover_foreground)
                                    .hover(hover)
                                    .active(pressed),
                            )
                            // The variant's foreground is also used while pressed,
                            // so it carries the hover colour and only the resting
                            // state is dimmed, like the window controls.
                            .text_color(foreground)
                            // A fixed square with fully rounded corners keeps the
                            // hover fill a true circle.
                            .size_5()
                            .p_0()
                            .rounded_full()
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
                    ),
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
            language_id: language,
            smooth_scroll,
            hover_scroll: SmoothScrollHandle::default(),
            minimap_state: Rc::new(RefCell::new(MinimapState::default())),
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
        self.overview_marks = overview_marks;
        self.sync_overview_ruler(cx);
        *self.line_severities.borrow_mut() = line_severities.clone();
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
                                let mapped_selection = if selection_reversed {
                                    mapped_end..mapped_start
                                } else {
                                    mapped_start..mapped_end
                                };
                                editor.update(cx, |state, cx| {
                                    state.replace_all(formatted.clone(), window, cx);
                                    state.set_selected_range(mapped_selection, cx);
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

fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Info => 1,
        Severity::Warning => 2,
        Severity::Error => 3,
    }
}

struct DiagnosticLineProvider {
    line_severities: Rc<RefCell<BTreeMap<usize, Severity>>>,
}

impl LineDecorationProvider for DiagnosticLineProvider {
    fn line_decorations(&self, rows: std::ops::Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let error_bg = cx.theme().danger.alpha(0.08);
        let warning_bg = cx.theme().warning.alpha(0.08);
        let info_bg = cx.theme().info.alpha(0.06);
        self.line_severities
            .borrow()
            .range(rows)
            .map(|(&row, &severity)| {
                let color = severity_band_color(severity, error_bg, warning_bg, info_bg);
                LineDecoration::new(row).with_background(color)
            })
            .collect()
    }
}

fn severity_band_color(
    severity: Severity,
    error: gpui_kit::Hsla,
    warning: gpui_kit::Hsla,
    info: gpui_kit::Hsla,
) -> gpui_kit::Hsla {
    match severity {
        Severity::Error => error,
        Severity::Warning => warning,
        Severity::Info => info,
    }
}

pub(crate) fn code_gutter_style(cx: &App) -> GutterStyle {
    let highlight = &cx.theme().highlight_theme.style;
    let mut style = GutterStyle::default().with_gap(px(11.));
    if let Some(color) = highlight.editor_line_number {
        style = style.with_line_number_color(color);
    }
    if let Some(color) = highlight.editor_active_line_number {
        style = style.with_active_line_number_color(color);
    }
    style
}

fn code_editor_style(cx: &App) -> InputEditorStyle {
    let theme = cx.theme();
    let highlight = &theme.highlight_theme.style;
    let mut style = InputEditorStyle {
        foreground: theme.foreground,
        muted_foreground: theme.muted_foreground,
        background: highlight.editor_background.unwrap_or(theme.background),
        border: theme.border,
        selection: theme.selection,
        caret: theme.caret,
        diagnostics: gpui_kit::base::input::DiagnosticColors {
            error: highlight.status.error(cx),
            warning: highlight.status.warning(cx),
            info: highlight.status.info(cx),
            hint: highlight.status.hint(cx),
        },
        highlight_styles: theme.highlight_theme.clone(),
        editor_invisible: highlight.editor_invisible,
        editor_active_line: highlight.editor_active_line,
        editor_gutter_background: highlight.editor_gutter_background,
        ..Default::default()
    };
    let muted_foreground = theme.muted_foreground;
    style.fold_icon_renderer = Some(Rc::new(move |ix, is_folded| {
        let icon = if is_folded {
            IconName::ChevronRight
        } else {
            IconName::ChevronDown
        };
        div()
            .id(("editor-fold-icon", ix))
            .test_support()
            .absolute()
            .left(px(2.))
            .top(px(-1.))
            .size(px(16.))
            .flex()
            .items_center()
            .justify_center()
            .child(Icon::new(icon).size(px(16.)).text_color(muted_foreground))
            .into_any_element()
    }));
    style
}

impl Render for EditorTabPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        self.render_count.set(self.render_count.get() + 1);
        self.synchronize_view(window, cx);
        self.update_bracket_highlights(cx);
        let scrollbar_style = self.shared.editor_scrollbar.get();
        let scrollbar_renderer = (scrollbar_style == ScrollbarStyle::Minimap).then(|| {
            Rc::new(
                |context: EditorScrollbarContext, _: &mut Window, _: &mut App| {
                    if context.axis() == ScrollbarAxis::Both {
                        Scrollbar::new(&context)
                            .axis(ScrollbarAxis::Horizontal)
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    }
                },
            ) as EditorScrollbarRenderer
        });
        self.editor.update(cx, |state, _| {
            state.set_scrollbar_renderer(scrollbar_renderer)
        });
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
            let text_system = window.text_system();
            let font_id = text_system.resolve_font(&font(mono_font_family.clone()));
            let char_advance = f64::from(f32::from(text_system.layout_width(
                font_id,
                mono_font_size,
                '0',
            )));
            let theme = cx.theme();
            let markers = self
                .line_severities
                .borrow()
                .iter()
                .map(|(&line, &severity)| {
                    let color = match severity {
                        Severity::Error => theme.danger,
                        Severity::Warning => theme.warning,
                        Severity::Info => theme.info,
                    };
                    (line, color)
                })
                .collect();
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
                    let module = menu_editor.upgrade().and_then(|editor| {
                        let editor = editor.read(cx);
                        let text = editor.value().to_string();
                        let offset = editor
                            .context_menu_offset()
                            .unwrap_or_else(|| editor.cursor());
                        word_at_offset(&text, offset).map(str::to_owned)
                    });
                    let module = module.filter(|name| {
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
                            format!("Create Testbench for {module}…"),
                            Box::new(CreateModuleTestbench {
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
            .size_full()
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
        div()
            .id(("smooth-scroll-editor", entity_id))
            .test_support()
            .size_full()
            .bg(editor_background)
            .font_family(mono_font_family)
            .text_size(mono_font_size)
            .child(editor_row)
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

fn map_offset_across_format(old: &str, new: &str, offset: usize) -> usize {
    let offset = floor_char_boundary(old, offset.min(old.len()));
    let old_non_whitespace = old.chars().filter(|character| !character.is_whitespace());
    let new_non_whitespace = new.chars().filter(|character| !character.is_whitespace());
    if !old_non_whitespace.eq(new_non_whitespace) {
        return map_offset_through_minimal_edit(old, new, offset);
    }

    let non_whitespace_before = old[..offset]
        .chars()
        .filter(|character| !character.is_whitespace())
        .count();
    let line_start = old[..offset].rfind('\n').map_or(0, |newline| newline + 1);
    let line_end = old[offset..]
        .find('\n')
        .map_or(old.len(), |newline| offset + newline);
    if old[line_start..offset]
        .chars()
        .any(|character| !character.is_whitespace())
        && old[offset..line_end].chars().all(char::is_whitespace)
    {
        return new
            .char_indices()
            .filter(|(_, character)| !character.is_whitespace())
            .nth(non_whitespace_before.saturating_sub(1))
            .map_or(new.len(), |(start, character)| start + character.len_utf8());
    }

    new.char_indices()
        .filter(|(_, character)| !character.is_whitespace())
        .nth(non_whitespace_before)
        .map_or(new.len(), |(start, _)| start)
}

fn map_offset_through_minimal_edit(old: &str, new: &str, offset: usize) -> usize {
    let Some((changed, replacement)) = minimal_text_edit(old, new) else {
        return offset.min(new.len());
    };
    let mapped = if offset <= changed.start {
        offset
    } else if offset >= changed.end {
        offset - (changed.end - changed.start) + replacement.len()
    } else {
        changed.start + (offset - changed.start).min(replacement.len())
    };
    floor_char_boundary(new, mapped.min(new.len()))
}

fn floor_char_boundary(text: &str, mut offset: usize) -> usize {
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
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

fn word_at_offset(text: &str, offset: usize) -> Option<&str> {
    let offset = floor_char_boundary(text, offset.min(text.len()));
    let bytes = text.as_bytes();
    if offset == bytes.len() || !is_module_name_byte(bytes[offset]) {
        return None;
    }
    let mut start = offset;
    while start > 0 && is_module_name_byte(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = offset;
    while end < bytes.len() && is_module_name_byte(bytes[end]) {
        end += 1;
    }
    Some(&text[start..end])
}

fn is_module_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

#[cfg(test)]
mod tests {
    use super::{map_offset_across_format, minimal_text_edit, word_at_offset};

    #[test]
    fn editor_context_word_is_taken_at_the_requested_offset() {
        let text = "module counter {}\nmodule other {}";

        assert_eq!(
            word_at_offset(text, text.find("counter").unwrap() + 3),
            Some("counter")
        );
        assert_eq!(
            word_at_offset(text, text.find("module").unwrap() + 2),
            Some("module")
        );
        assert_eq!(
            word_at_offset(text, text.find("counter").unwrap() - 1),
            None
        );
    }

    #[test]
    fn formatted_offsets_follow_identifiers_across_indentation() {
        let old = "module top {\nsig value = 1;\n}";
        let new = "module top {\n    sig value = 1;\n}";
        let old_offset = old.find("value").unwrap() + 2;
        let new_offset = map_offset_across_format(old, new, old_offset);

        assert_eq!(&new[new_offset..new_offset + 1], "l");
        assert_eq!(new_offset, new.find("value").unwrap() + 2);
    }

    #[test]
    fn formatted_offsets_in_leading_whitespace_move_before_the_token() {
        let old = "module top {\n  sig value = 1;\n}";
        let new = "module top {\n    sig value = 1;\n}";
        let mapped = map_offset_across_format(old, new, old.find("sig").unwrap() - 1);

        assert_eq!(mapped, new.find("sig").unwrap());
    }

    #[test]
    fn formatted_offsets_in_trailing_whitespace_stay_after_the_line_token() {
        let old = "sig value   \nnext";
        let new = "sig value\nnext";
        let mapped = map_offset_across_format(old, new, old.find("   ").unwrap() + 2);

        assert_eq!(mapped, new.find('\n').unwrap());
    }

    #[test]
    fn formatted_offsets_preserve_selection_and_unicode_boundaries() {
        let old = "😀\n    signal_name";
        let new = "😀\nsignal_name";
        let selection = old.find("signal").unwrap() + 2..old.find("signal").unwrap() + 8;
        let mapped = map_offset_across_format(old, new, selection.start)
            ..map_offset_across_format(old, new, selection.end);

        assert!(new.is_char_boundary(mapped.start));
        assert!(new.is_char_boundary(mapped.end));
        assert_eq!(&new[mapped], "gnal_n");
    }

    #[test]
    fn formatted_offsets_at_end_of_text_remain_at_the_end() {
        let old = "😀\n  ";
        let new = "😀\n";

        assert_eq!(map_offset_across_format(old, new, old.len()), new.len());
    }

    #[test]
    fn formatted_offset_falls_back_to_minimal_edit_for_changed_tokens() {
        let old = "sig value = 1;";
        let new = "sig other = 1;";
        let mapped = map_offset_across_format(old, new, old.find(" =").unwrap());

        assert_eq!(&new[mapped..mapped + 2], " =");
    }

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
