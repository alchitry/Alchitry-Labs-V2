mod code_actions;
mod commenting;
mod debugger_probe;
mod diagnostics;
mod formatting;
mod git_diff;
mod hover;
mod rename;
mod style;
mod symbol_highlights;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    time::Duration,
};

use alchitry_diagnostics::{Diagnostic as ProjectDiagnostic, FileId, Severity};
use alchitry_project::{FileRole, Language};
use alchitry_sim::TestStatus;
use gpui_kit::{
    base::{
        StyledExt, TestSupportExt,
        dock::PanelInfo,
        input::{
            Backspace, Cut, Delete, DeleteToBeginningOfLine, DeleteToEndOfLine,
            DeleteToNextWordEnd, DeleteToPreviousWordStart, Enter, Escape, GutterColumn,
            GutterDecoration, GutterDecorationCollection, Indent, IndentInline, Outdent,
            OutdentInline, OverviewRulerDecoration, OverviewRulerDecorationCollection,
            OverviewRulerLane, Paste, RangeDecoration, RangeDecorationCollection,
            RangeDecorationStyle, Redo, Replace, RopeExt as _, Search, TextDecoration,
            TextDecorationCollection, Undo,
        },
    },
    component::{
        ActiveTheme, Icon, Sizable,
        dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState, TabGroup},
        input::{Editor, EditorState, InputEvent, InputState, TabSize, default_context_menu},
        native_menu::NativeMenu,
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
    services::{
        document::ExternalFileState,
        git::{GitLineChange, diff_lines},
        jobs::SimulationJobConfig,
        settings::ScrollbarStyle,
    },
    ui::{
        EditorChrome, EditorSearchBar, Minimap, MinimapSource, MinimapState, PanelToolbar,
        SmoothEditorScroll, SmoothScrollEditor, SmoothScrollHandle, fading_tab_close_button,
        horizontal_only_scrollbar_renderer, primary_button, secondary_button, tab_close_button,
    },
    workspace::{
        SharedWorkspace, TimingEditorHighlight, WorkspaceShell,
        actions::{
            AddDebuggerProbeSignals, CreateModuleTestbench, CreateSystemVerilogTestbench,
            FindReferencesAt, FormatDocument, PreviewGeneratedSystemVerilog,
            RemoveDebuggerProbeSignals, RenameSymbol, RenameSymbolAt, ShowCodeActions,
            SplitEditorRight, ToggleEditorLineWrap, ToggleLineComment,
        },
        navigation::NavigationLocation,
        workflows::project::find_module_declaration,
    },
};

use code_actions::{CodeActionsMenu, PanelCodeActionProvider};
use commenting::{compute_toggle_line_comment, line_comment_prefix};
use diagnostics::severity_rank;
use formatting::{editor_language, map_offset_across_format, word_at_offset};
pub(crate) use formatting::{map_offset_across_edit, minimal_text_edit};
use git_diff::build_git_decorations;
use hover::{PanelHoverProvider, SymbolHover};
use rename::RenameSymbolSession;
pub(crate) use style::{code_editor_style, code_gutter_style};
use symbol_highlights::{
    SymbolHighlightStateKey, cursor_touches_candidate_symbol, supports_symbol_highlights,
};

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
    minimap_refresh_task: Option<Task<()>>,
    last_scrollbar_style: Option<ScrollbarStyle>,
    cached_char_advance: Option<(SharedString, Pixels, f64)>,
    cached_markers: Option<CachedMinimapMarkers>,
    overview_decorations: OverviewRulerDecorationCollection,
    overview_marks: Vec<OverviewRulerDecoration>,
    git_gutter_decorations: Option<GutterDecorationCollection>,
    git_overview_marks: Vec<OverviewRulerDecoration>,
    git_line_changes: Vec<GitLineChange>,
    last_git_gutter_key: Option<(u64, u64, bool)>,
    git_gutter_refresh_task: Option<Task<()>>,
    synchronizing_view: bool,
    timing_minimap_colors: BTreeMap<usize, Hsla>,
    timing_range_decorations: RangeDecorationCollection,
    timing_gutter_decorations: Option<GutterDecorationCollection>,
    timing_overview_marks: Vec<OverviewRulerDecoration>,
    last_timing_highlight_key: Option<(Option<TimingEditorHighlight>, u64, bool)>,
    can_scroll: Rc<Cell<bool>>,
    overview_shown: bool,
    line_severities: BTreeMap<usize, Severity>,
    pub(crate) diagnostic_text_decorations: TextDecorationCollection,
    bracket_decorations: RangeDecorationCollection,
    last_bracket_state: Option<(usize, u64, bool)>,
    symbol_highlight_decorations: RangeDecorationCollection,
    symbol_highlight_ranges: Vec<std::ops::Range<usize>>,
    symbol_highlight_cache_key: Option<(u64, u64)>,
    symbol_highlight_is_dark: bool,
    last_symbol_highlight_state: Option<SymbolHighlightStateKey>,
    _symbol_highlight_task: Option<Task<()>>,
    analysis_epoch: u64,
    last_cursor_state: Option<(usize, usize, usize)>,
    pending_click_origin: Option<NavigationLocation>,
    pub(crate) symbol_hover: Option<SymbolHover>,
    pub(crate) code_actions_menu: Option<CodeActionsMenu>,
    pub(crate) code_actions_focus: FocusHandle,
    pub(super) _code_actions_task: Option<Task<()>>,
    pub(crate) rename_symbol: Option<RenameSymbolSession>,
    pub(crate) rename_input: Entity<InputState>,
    pub(super) _rename_task: Option<Task<()>>,
    synced_revision: u64,
    shell: WeakEntity<WorkspaceShell>,
    tab_group: Option<WeakEntity<TabGroup>>,
    /// Set by the dock tab renderer when the cursor enters or leaves the
    /// whole tab, so the close button fades in and out with the tab's hover
    /// highlight rather than only with the title text.
    pub(crate) title_hovered: Rc<Cell<bool>>,
    _subscription: Subscription,
    _rename_input_subscription: Subscription,
    _cursor_observer: Subscription,
    _focus_in_subscription: Subscription,
    _focus_out_subscription: Subscription,
    #[cfg(test)]
    render_count: std::cell::Cell<usize>,
}

impl EventEmitter<PanelEvent> for EditorTabPanel {}
impl EventEmitter<DocumentChanged> for EditorTabPanel {}
impl EventEmitter<DocumentFocusLost> for EditorTabPanel {}

#[derive(Clone, Debug)]
pub(crate) struct DocumentChanged {
    pub(crate) file: FileId,
    pub(crate) edit: Option<(std::ops::Range<usize>, usize)>,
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

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if active {
            let changed = *self.shared.active_file.borrow() != Some(self.file);
            *self.shared.active_file.borrow_mut() = Some(self.file);
            let shell = self.shell.clone();
            let file = self.file;
            let panel_id = cx.entity_id();
            window.defer(cx, move |window, cx| {
                let _ = shell.update(cx, |shell, cx| {
                    shell.on_editor_panel_activated(panel_id, file, window, cx);
                    if changed {
                        cx.notify();
                    }
                });
            });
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
        let close_visible = active || hovered.get();
        div()
            .id(format!("editor-tab-{}", self.file.0))
            .flex()
            .items_center()
            .gap(rems(0.5))
            .test_support()
            .child(
                div()
                    .id(format!("editor-tab-label-{}", self.file.0))
                    .test_support()
                    .child(label),
            )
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

    #[cfg(test)]
    pub(crate) fn git_line_changes(&self) -> &[GitLineChange] {
        &self.git_line_changes
    }

    #[cfg(test)]
    pub(crate) fn has_git_gutter_collection(&self) -> bool {
        self.git_gutter_decorations.is_some()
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
            let mut state = EditorState::new(window, cx)
                .language(language)
                .searchable(false)
                .line_number(true)
                .folding(true)
                .gutter_order([
                    GutterColumn::Decorations,
                    GutterColumn::FoldIcons,
                    GutterColumn::LineNumbers,
                    GutterColumn::Icons,
                ])
                .indent_guides(true)
                .soft_wrap(shared.editor_line_wrap.get())
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .default_value(document.text.clone());
            state.set_readonly(document.read_only, cx);
            state
        });
        let search_bar = EditorSearchBar::new(&editor, window, cx);
        let rename_input = cx.new(|cx| InputState::new(window, cx).placeholder("New symbol name"));
        let provider = Rc::new(WorkspaceLanguageProvider::new(shared.clone(), file));
        let show_document = show_document_handler(shared.clone(), shell.clone());
        let hover_provider = Rc::new(PanelHoverProvider {
            inner: provider.clone(),
            panel: cx.weak_entity(),
        });
        let code_action_provider = Rc::new(PanelCodeActionProvider {
            panel: cx.weak_entity(),
        });
        let can_scroll = Rc::new(Cell::new(false));
        let (
            overview_decorations,
            diagnostic_text_decorations,
            symbol_highlight_decorations,
            bracket_decorations,
            timing_range_decorations,
        ) = editor.update(cx, |state, cx| {
            state.set_highlighter_factory(highlighter_factory(), cx);
            state.set_highlighter(language, cx);
            state
                .lsp_mut()
                .set_completion_highlighter(Rc::new(fuzzy_completion_highlights));
            state.lsp_mut().completion_provider = Some(provider.clone());
            state.lsp_mut().hover_provider = Some(hover_provider);
            state.lsp_mut().inlay_hint_provider = Some(provider.clone());
            state.lsp_mut().definition_provider = Some(provider);
            state.lsp_mut().show_document = Some(show_document);
            state
                .lsp_mut()
                .code_action_providers
                .push(code_action_provider);
            (
                state.create_overview_ruler_decorations_collection(Vec::new(), cx),
                state.create_decorations_collection(Vec::new(), cx),
                state.create_range_decorations_collection(Vec::new(), cx),
                state.create_range_decorations_collection(Vec::new(), cx),
                state.create_range_decorations_collection(Vec::new(), cx),
            )
        });
        let subscription = cx.subscribe(&editor, move |this, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && !this.synchronizing_view {
                this.update_document(state.read(cx).value().to_string(), cx);
            }
        });
        let rename_input_subscription = cx.subscribe_in(
            &rename_input,
            window,
            move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.submit_rename_symbol(window, cx);
                }
                InputEvent::Change => {
                    if let Some(active) = this.rename_symbol.as_mut()
                        && active.error.take().is_some()
                    {
                        cx.notify();
                    }
                }
                _ => {}
            },
        );
        let cursor_observer = cx.observe(&editor, move |this, _, cx| {
            this.update_bracket_highlights(cx);
            this.refresh_symbol_highlights(cx);
            this.notify_cursor_position_if_changed(cx);
        });
        let editor_focus_handle = editor.focus_handle(cx);
        let focus_in_subscription =
            cx.on_focus_in(&editor_focus_handle, window, |this, window, cx| {
                let changed = *this.shared.active_file.borrow() != Some(this.file);
                if changed {
                    *this.shared.active_file.borrow_mut() = Some(this.file);
                }
                let shell = this.shell.clone();
                let file = this.file;
                let panel_id = cx.entity_id();
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.on_editor_panel_activated(panel_id, file, window, cx);
                        if changed {
                            cx.notify();
                        }
                    });
                });
            });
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
            minimap_refresh_task: None,
            last_scrollbar_style: None,
            cached_char_advance: None,
            cached_markers: None,
            overview_decorations,
            overview_marks: Vec::new(),
            git_gutter_decorations: None,
            git_overview_marks: Vec::new(),
            git_line_changes: Vec::new(),
            last_git_gutter_key: None,
            git_gutter_refresh_task: None,
            synchronizing_view: false,
            timing_minimap_colors: BTreeMap::new(),
            timing_range_decorations,
            timing_gutter_decorations: None,
            timing_overview_marks: Vec::new(),
            last_timing_highlight_key: None,
            can_scroll,
            overview_shown: false,
            line_severities: BTreeMap::new(),
            diagnostic_text_decorations,
            bracket_decorations,
            last_bracket_state: None,
            symbol_highlight_decorations,
            symbol_highlight_ranges: Vec::new(),
            symbol_highlight_cache_key: None,
            symbol_highlight_is_dark: cx.theme().is_dark(),
            last_symbol_highlight_state: None,
            _symbol_highlight_task: None,
            analysis_epoch: 0,
            last_cursor_state: None,
            pending_click_origin: None,
            symbol_hover: None,
            code_actions_menu: None,
            code_actions_focus: cx.focus_handle(),
            _code_actions_task: None,
            rename_symbol: None,
            rename_input,
            _rename_task: None,
            synced_revision: initial_revision,
            shell,
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            _subscription: subscription,
            _rename_input_subscription: rename_input_subscription,
            _cursor_observer: cursor_observer,
            _focus_in_subscription: focus_in_subscription,
            _focus_out_subscription: focus_out_subscription,
            #[cfg(test)]
            render_count: std::cell::Cell::new(0),
        };
        let initial_diagnostics = panel.shared.diagnostics.borrow().clone();
        panel.apply_diagnostics(&initial_diagnostics, cx);
        panel.update_git_gutter(cx);
        panel.update_bracket_highlights(cx);
        panel.refresh_symbol_highlights(cx);
        panel.last_cursor_state = Some(panel.cursor_status(cx));
        Some(panel)
    }

    /// Returns `(line_1_based, col_1_based, selected_chars)`.
    pub(crate) fn cursor_status(&self, cx: &App) -> (usize, usize, usize) {
        let state = self.editor.read(cx);
        let pos = state.cursor_position();
        let selected_chars = if state.selected_range().is_empty() {
            0
        } else {
            state.selected_value().chars().count()
        };
        (
            pos.line as usize + 1,
            pos.character as usize + 1,
            selected_chars,
        )
    }

    fn notify_cursor_position_if_changed(&mut self, cx: &mut Context<Self>) {
        let status = self.cursor_status(cx);
        if self.last_cursor_state == Some(status) {
            return;
        }
        self.last_cursor_state = Some(status);
        let shell = self.shell.clone();
        cx.defer(move |cx| {
            let _ = shell.update(cx, |_, cx| cx.notify());
        });
    }

    pub(crate) fn stop_smooth_scroll(&self) {
        self.smooth_scroll.stop();
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = &self.tab_group {
            let _ = group.update(cx, |_, cx| cx.notify());
        }
    }

    fn update_document(&mut self, text: String, cx: &mut Context<Self>) {
        let should_track_edit = self
            .shell
            .upgrade()
            .is_some_and(|shell| shell.read(cx).navigation_history.has_file(self.file));
        let edit = should_track_edit
            .then(|| {
                self.shared
                    .documents
                    .borrow()
                    .get(self.file)
                    .filter(|doc| !doc.read_only && doc.text != text)
                    .and_then(|doc| minimal_text_edit(&doc.text, &text))
                    .map(|(range, replacement)| (range, replacement.len()))
            })
            .flatten();
        if !self
            .shared
            .documents
            .borrow_mut()
            .update_text(self.file, text.clone())
        {
            return;
        }
        let doc_meta = {
            let documents = self.shared.documents.borrow();
            documents
                .get(self.file)
                .map(|doc| (doc.id, doc.path.clone(), doc.role, doc.revision))
        };
        let Some((doc_id, doc_path, doc_role, doc_revision)) = doc_meta else {
            return;
        };
        self.synced_revision = doc_revision;
        self.dismiss_symbol_hover(cx);
        self.dismiss_code_actions(None, cx);
        self.dismiss_rename_symbol(None, cx);
        self.last_symbol_highlight_state = None;
        self.clear_symbol_highlights(cx);
        if let Some(session) = self.shared.session.borrow().as_ref() {
            match session.analysis.update_document(
                doc_id,
                doc_path.clone(),
                text,
                doc_role,
                doc_revision,
            ) {
                Ok(_) => {
                    *self.shared.status.borrow_mut() = format!(
                        "Analyzing {} · revision {}",
                        doc_path.display(),
                        doc_revision
                    );
                }
                Err(error) => {
                    *self.shared.status.borrow_mut() = format!("Analysis update failed: {error}");
                }
            }
        }
        self.update_git_gutter(cx);
        self.refresh_symbol_highlights(cx);
        self.notify_tab_group(cx);
        cx.emit(DocumentChanged {
            file: self.file,
            edit,
        });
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
            self.update_git_gutter(cx);
            return;
        }
        let Some((range, replacement)) = minimal_text_edit(&current, &updated_text) else {
            return;
        };
        self.synchronizing_view = true;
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
        self.synchronizing_view = false;
        self.update_git_gutter(cx);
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
        self.overview_marks = overview_marks;
        self.sync_overview_ruler(cx);
        self.line_severities = line_severities;
        self.cached_markers = None;
        self.analysis_epoch = self.analysis_epoch.wrapping_add(1);
        self.last_symbol_highlight_state = None;
    }

    pub(crate) fn refresh_inlay_hints_if_hls(&mut self, cx: &mut App) {
        let is_hls = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .is_some_and(|doc| doc.language == Language::Lucid && doc.text.contains("hls"));
        if !is_hls {
            return;
        }
        self.editor.update(cx, |state, cx| {
            state.refresh(cx);
        });
    }

    pub(crate) fn sync_overview_ruler(&mut self, cx: &mut App) {
        let has_marks = !self.overview_marks.is_empty()
            || !self.git_overview_marks.is_empty()
            || !self.timing_overview_marks.is_empty();
        if self.shared.editor_scrollbar.get() == ScrollbarStyle::Minimal
            && self.can_scroll.get()
            && has_marks
        {
            let mut combined = Vec::with_capacity(
                self.overview_marks.len()
                    + self.git_overview_marks.len()
                    + self.timing_overview_marks.len(),
            );
            combined.extend(self.overview_marks.iter().cloned());
            combined.extend(self.git_overview_marks.iter().cloned());
            combined.extend(self.timing_overview_marks.iter().cloned());
            self.overview_decorations.set(combined, cx);
            self.overview_shown = true;
        } else {
            self.overview_decorations.clear(cx);
            self.overview_shown = false;
        }
    }

    pub(crate) fn update_timing_highlights(&mut self, cx: &mut App) {
        let doc_info = {
            let documents = self.shared.documents.borrow();
            documents
                .get(self.file)
                .map(|doc| (doc.path.clone(), doc.revision))
        };
        let Some((doc_path, doc_revision)) = doc_info else {
            return;
        };
        let highlight = self.shared.timing_highlight.borrow().clone();
        let is_dark = cx.theme().is_dark();
        let key = (highlight.clone(), doc_revision, is_dark);
        if self.last_timing_highlight_key.as_ref() == Some(&key) {
            return;
        }
        self.last_timing_highlight_key = Some(key);

        let clear = |this: &mut Self, cx: &mut App| {
            this.timing_range_decorations.clear(cx);
            if let Some(collection) = this.timing_gutter_decorations.take() {
                collection.dispose(cx);
            }
            if !this.timing_minimap_colors.is_empty() {
                this.timing_minimap_colors.clear();
                this.cached_markers = None;
            }
            if !this.timing_overview_marks.is_empty() {
                this.timing_overview_marks.clear();
                this.sync_overview_ruler(cx);
            }
        };

        let Some(highlight) = highlight else {
            clear(self, cx);
            return;
        };

        let project_root = self
            .shared
            .session
            .borrow()
            .as_ref()
            .and_then(|s| s.info.path.parent().map(std::path::Path::to_path_buf));
        let doc_norm = doc_path.to_string_lossy().replace('\\', "/");
        let rel_doc = project_root
            .as_deref()
            .and_then(|root| doc_path.strip_prefix(root).ok())
            .map(|p| p.to_string_lossy().replace('\\', "/"));

        let matching_entries: Vec<_> = highlight
            .entries
            .iter()
            .filter(|entry| {
                let target = entry.lucid_file.replace('\\', "/");
                doc_norm == target
                    || rel_doc.as_deref() == Some(target.as_str())
                    || doc_norm.ends_with(&format!("/{target}"))
            })
            .collect();

        if matching_entries.is_empty() {
            clear(self, cx);
            return;
        }

        // Distinct non-warning / non-error palette so timing highlights are never
        // confused with compiler warnings (amber) or errors (red).
        let (endpoint_base, hop_base): (Hsla, Hsla) = if highlight.is_failing {
            if is_dark {
                (rgb(0xe879f9).into(), rgb(0xa78bfa).into())
            } else {
                (rgb(0xc026d3).into(), rgb(0x7c3aed).into())
            }
        } else if is_dark {
            (rgb(0x22d3ee).into(), rgb(0x818cf8).into())
        } else {
            (rgb(0x0891b2).into(), rgb(0x4f46e5).into())
        };
        let (endpoint_fill_alpha, hop_fill_alpha) =
            if is_dark { (0.20, 0.14) } else { (0.16, 0.11) };

        let rope = self.editor.read(cx).text().clone();
        let clamp_boundary = |offset: usize| {
            let mut o = offset.min(rope.len());
            while o > 0 && !rope.is_char_boundary(o) {
                o -= 1;
            }
            o
        };

        let mut row_is_endpoint: BTreeMap<usize, bool> = BTreeMap::new();
        let mut range_decorations = Vec::new();
        for entry in matching_entries {
            let start = clamp_boundary(entry.offset);
            let row = rope.offset_to_position(start).line as usize;
            row_is_endpoint
                .entry(row)
                .and_modify(|is_ep| *is_ep |= entry.is_endpoint)
                .or_insert(entry.is_endpoint);

            let line_end = clamp_boundary(rope.line_end_offset(row));
            let end = entry
                .end
                .map(clamp_boundary)
                .filter(|&e| e > start)
                .unwrap_or_else(|| {
                    if start >= line_end {
                        return start;
                    }
                    let rest = rope.slice(start..line_end).to_string();
                    let ident_len: usize = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .map(char::len_utf8)
                        .sum();
                    clamp_boundary(start + ident_len)
                });

            if end > start {
                let (base, fill_alpha) = if entry.is_endpoint {
                    (endpoint_base, endpoint_fill_alpha)
                } else {
                    (hop_base, hop_fill_alpha)
                };
                range_decorations.push(
                    RangeDecoration::new(start..end)
                        .with_style(RangeDecorationStyle::Fill)
                        .with_color(base.alpha(fill_alpha)),
                );
            }
        }

        let mut minimap_colors = BTreeMap::new();
        let mut gutter_marks = Vec::with_capacity(row_is_endpoint.len());
        let mut overview_marks = Vec::with_capacity(row_is_endpoint.len());

        for (row, is_endpoint) in row_is_endpoint {
            let base = if is_endpoint { endpoint_base } else { hop_base };
            minimap_colors.insert(row, base);

            let line_start = clamp_boundary(rope.line_start_offset(row));
            let line_end = clamp_boundary(rope.line_end_offset(row));
            let row_range = if line_end > line_start {
                line_start..line_end
            } else if line_start < rope.len() {
                let mut next = (line_start + 1).min(rope.len());
                while next < rope.len() && !rope.is_char_boundary(next) {
                    next += 1;
                }
                line_start..next
            } else {
                line_start..line_start
            };
            gutter_marks.push(GutterDecoration::new(row_range.clone()).with_color(base));
            overview_marks.push(
                OverviewRulerDecoration::new(row_range)
                    .with_lane(OverviewRulerLane::Full)
                    .with_color(base),
            );
        }

        self.timing_range_decorations.set(range_decorations, cx);
        if let Some(collection) = &self.timing_gutter_decorations {
            collection.set(gutter_marks, cx);
        } else {
            let collection = self.editor.update(cx, |state, cx| {
                state.create_gutter_decorations_collection(gutter_marks, cx)
            });
            self.timing_gutter_decorations = Some(collection);
        }
        self.timing_minimap_colors = minimap_colors;
        self.cached_markers = None;
        self.timing_overview_marks = overview_marks;
        self.sync_overview_ruler(cx);
    }

    pub(crate) fn update_git_gutter(&mut self, cx: &mut Context<Self>) {
        let doc_info = {
            let documents = self.shared.documents.borrow();
            documents
                .get(self.file)
                .map(|doc| (doc.path.clone(), doc.revision, doc.read_only))
        };
        let Some((path, doc_revision, read_only)) = doc_info else {
            return;
        };
        let git_revision = self.shared.git.borrow().revision;
        let is_dark = cx.theme().is_dark();
        let key = (doc_revision, git_revision, is_dark);
        if self.last_git_gutter_key == Some(key) {
            return;
        }
        let only_doc_edited = self
            .last_git_gutter_key
            .is_some_and(|(_, prev_git, prev_dark)| {
                prev_git == git_revision && prev_dark == is_dark
            });
        self.last_git_gutter_key = Some(key);

        let head_entry = {
            let git = self.shared.git.borrow();
            if read_only || !git.snapshot.is_repo() {
                None
            } else {
                git.head_content_for(&path)
                    .map(|opt| opt.map(str::to_owned))
            }
        };

        let Some(head_text) = head_entry else {
            self.git_gutter_refresh_task = None;
            if let Some(collection) = self.git_gutter_decorations.take() {
                collection.dispose(cx);
            }
            self.git_line_changes.clear();
            self.git_overview_marks.clear();
            self.sync_overview_ruler(cx);
            return;
        };

        // During interactive typing in a Git-tracked file, debounce & offload `diff_lines`
        // onto the background executor so large-file keystrokes stay well under 6.94 ms.
        // Initial load, git status refreshes, theme flips, and tests still update immediately.
        #[cfg(not(test))]
        if only_doc_edited && self.git_gutter_decorations.is_some() {
            let current_text = self
                .shared
                .documents
                .borrow()
                .get(self.file)
                .filter(|doc| doc.revision == self.synced_revision)
                .map(|doc| doc.text.clone())
                .unwrap_or_else(|| self.editor.read(cx).value().to_string());
            self.git_gutter_refresh_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(75))
                    .await;
                let (current_text, changes) = cx
                    .background_executor()
                    .spawn(async move {
                        let changes = diff_lines(head_text.as_deref(), &current_text);
                        (current_text, changes)
                    })
                    .await;
                let _ = this.update(cx, |panel, cx| {
                    if panel.last_git_gutter_key != Some(key) {
                        return;
                    }
                    panel.git_gutter_refresh_task = None;
                    panel.apply_git_gutter_changes(&current_text, changes, cx);
                    cx.notify();
                });
            }));
            return;
        }
        let _ = only_doc_edited;

        self.git_gutter_refresh_task = None;
        let current_text = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .filter(|doc| doc.revision == self.synced_revision)
            .map(|doc| doc.text.clone())
            .unwrap_or_else(|| self.editor.read(cx).value().to_string());
        let changes = diff_lines(head_text.as_deref(), &current_text);
        self.apply_git_gutter_changes(&current_text, changes, cx);
    }

    fn apply_git_gutter_changes(
        &mut self,
        current_text: &str,
        changes: Vec<GitLineChange>,
        cx: &mut App,
    ) {
        let (gutter_marks, overview_marks) = build_git_decorations(current_text, &changes, cx);
        if let Some(collection) = &self.git_gutter_decorations {
            collection.set(gutter_marks, cx);
        } else {
            let collection = self.editor.update(cx, |state, cx| {
                state.create_gutter_decorations_collection(gutter_marks, cx)
            });
            self.git_gutter_decorations = Some(collection);
        }
        self.git_line_changes = changes;
        self.git_overview_marks = overview_marks;
        self.sync_overview_ruler(cx);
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

    fn is_read_only(&self) -> bool {
        self.shared
            .documents
            .borrow()
            .get(self.file)
            .is_some_and(|document| document.read_only)
    }

    fn notify_read_only_edit_attempt(&self, window: &mut Window, cx: &mut Context<Self>) {
        let shell = self.shell.clone();
        let file = self.file;
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                shell.prompt_read_only_file(file, window, cx);
            });
        });
    }

    pub(crate) fn toggle_line_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((language, read_only)) = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .map(|doc| (doc.language, doc.read_only))
        else {
            return;
        };
        if read_only {
            self.notify_read_only_edit_attempt(window, cx);
            return;
        }
        let Some(prefix) = line_comment_prefix(language) else {
            return;
        };
        let (text, selections) = {
            let state = self.editor.read(cx);
            (state.value().to_string(), state.selections())
        };
        let Some(edit) = compute_toggle_line_comment(&text, &selections, prefix) else {
            return;
        };
        self.editor.update(cx, |state, cx| {
            let rope = state.text();
            let range_utf16 = rope.offset_to_offset_utf16(edit.replace_range.start)
                ..rope.offset_to_offset_utf16(edit.replace_range.end);
            state.replace_text_in_range(Some(range_utf16), &edit.replacement, window, cx);
            if edit.new_selections.len() == 1 {
                let (range, reversed) = edit.new_selections[0].clone();
                state.set_selected_range_with_direction(range, reversed, cx);
            } else {
                state.set_selections(edit.new_selections, cx);
            }
        });
    }

    pub(crate) fn format_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.shared.documents.borrow().get(self.file).cloned() else {
            return;
        };
        if document.read_only {
            *self.shared.status.borrow_mut() = "Read-only files cannot be formatted.".to_owned();
            self.notify_read_only_edit_attempt(window, cx);
            cx.notify();
            return;
        }
        let receiver = {
            let session_ref = self.shared.session.borrow();
            let Some(session) = session_ref.as_ref() else {
                return;
            };
            let sv_options = Some(alchitry_project::SvFormatOptions {
                indent: self.shared.sv_indent_spaces.get().clamp(1, 8),
                ..Default::default()
            });
            session
                .analysis
                .format_with_options(self.file, document.revision, sv_options)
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

    fn schedule_minimap_refresh(&mut self, cx: &mut Context<Self>) {
        if self.minimap_refresh_task.is_some() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            let snapshot = this
                .update(cx, |panel, cx| {
                    let revision = panel
                        .shared
                        .documents
                        .borrow()
                        .get(panel.file)
                        .map_or(panel.synced_revision, |document| document.revision);
                    let foreground = cx.theme().foreground;
                    let palette = crate::theme::current_syntax_palette();
                    let language_id = panel.language_id;
                    let text = panel.editor.read(cx).value().to_string();
                    (revision, foreground, palette, language_id, text)
                })
                .ok();
            let Some((revision, foreground, palette, language_id, text)) = snapshot else {
                return;
            };
            let built = cx
                .background_executor()
                .spawn(async move {
                    let spans =
                        language::highlight_code_block_with_palette(language_id, &text, palette)
                            .into_iter()
                            .map(|(range, style)| (range, style.color.unwrap_or(foreground)))
                            .collect::<Vec<_>>();
                    MinimapSource::new(revision, text, spans, foreground)
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.minimap_refresh_task = None;
                panel
                    .minimap_state
                    .borrow_mut()
                    .install_source(revision, foreground, built);
                cx.notify();
            });
        });
        self.minimap_refresh_task = Some(task);
    }
}

impl Render for EditorTabPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        self.render_count.set(self.render_count.get() + 1);
        self.synchronize_view(window, cx);
        self.update_git_gutter(cx);
        self.update_timing_highlights(cx);
        self.update_bracket_highlights(cx);
        self.refresh_symbol_highlights(cx);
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
        let code_actions_popover = self.render_code_actions_popover(window, cx);
        let rename_popover = self.render_rename_popover(window, cx);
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
            let cached = self.minimap_state.borrow().cached_source();
            let needs_refresh = self
                .minimap_state
                .borrow()
                .needs_source_refresh(revision, foreground);
            let source = match cached {
                Some(existing) if needs_refresh => {
                    self.schedule_minimap_refresh(cx);
                    existing
                }
                Some(existing) => existing,
                None => self
                    .minimap_state
                    .borrow_mut()
                    .ensure_source(revision, foreground, || {
                        let text = self.editor.read(cx).value().to_string();
                        let spans = language::highlight_code_block(language_id, &text)
                            .into_iter()
                            .map(|(range, style)| (range, style.color.unwrap_or(foreground)))
                            .collect::<Vec<_>>();
                        (text, spans)
                    }),
            };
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
                    let mut combined: Vec<(usize, Hsla)> = self
                        .line_severities
                        .iter()
                        .map(|(&line, &severity)| {
                            let color = match severity {
                                Severity::Error => marker_palette.0,
                                Severity::Warning => marker_palette.1,
                                Severity::Info => marker_palette.2,
                            };
                            (line, color)
                        })
                        .collect();
                    combined.extend(
                        self.timing_minimap_colors
                            .iter()
                            .map(|(&line, &color)| (line, color)),
                    );
                    let built = Rc::new(combined);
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
                    let (is_lucid, is_testbench, doc_language) = shared_for_context_menu
                        .documents
                        .borrow()
                        .get(file)
                        .map_or((false, false, Language::Lucid), |doc| {
                            (
                                doc.language == Language::Lucid,
                                doc.role == FileRole::Test,
                                doc.language,
                            )
                        });
                    let (context_offset, module, debugger_probe, can_rename, can_find_references) =
                        match menu_editor.upgrade() {
                            Some(editor) => {
                                let editor = editor.read(cx);
                                let text = editor.value().to_string();
                                let offset = editor
                                    .context_menu_offset()
                                    .unwrap_or_else(|| editor.cursor());
                                let module = (!is_testbench)
                                    .then(|| word_at_offset(&text, offset).map(str::to_owned))
                                    .flatten()
                                    .filter(|name| {
                                        find_module_declaration(&shared_for_context_menu, name)
                                            .is_some()
                                    });
                                let debugger_probe = (matches!(
                                    doc_language,
                                    Language::Lucid | Language::SystemVerilog
                                ) && !is_testbench)
                                    .then(|| {
                                        let hierarchy = shared_for_context_menu.hierarchy.borrow();
                                        let documents = shared_for_context_menu.documents.borrow();
                                        debugger_probe::resolve_debugger_probe_target(
                                            file, &text, offset, &hierarchy, &documents,
                                        )
                                    })
                                    .flatten();
                                let touches_symbol = supports_symbol_highlights(doc_language)
                                    && cursor_touches_candidate_symbol(doc_language, &text, offset);
                                let can_rename = !read_only && touches_symbol;
                                (
                                    Some(offset),
                                    module,
                                    debugger_probe,
                                    can_rename,
                                    touches_symbol,
                                )
                            }
                            None => (None, None, None, false, false),
                        };
                    let menu = match menu_editor.upgrade() {
                        Some(editor) => {
                            default_context_menu(menu, editor.read(cx).context_menu_capabilities())
                                .separator()
                        }
                        None => menu,
                    };
                    let menu = if let Some(offset) = context_offset.filter(|_| can_rename) {
                        menu.menu("Rename Symbol…", Box::new(RenameSymbolAt { offset }))
                    } else {
                        menu
                    };
                    let menu = if let Some(offset) = context_offset.filter(|_| can_find_references)
                    {
                        menu.menu("Find All References", Box::new(FindReferencesAt { offset }))
                    } else {
                        menu
                    };
                    let menu = if let Some(probe) = debugger_probe {
                        let probed = shared_for_context_menu.debugger_probe_paths.borrow();
                        if probe.paths.len() == 1 {
                            let path = &probe.paths[0];
                            if probed.contains(path) {
                                menu.menu(
                                    "Remove from Debugger",
                                    Box::new(RemoveDebuggerProbeSignals {
                                        paths: vec![path.clone().into()],
                                    }),
                                )
                            } else {
                                menu.menu(
                                    "Add to Debugger",
                                    Box::new(AddDebuggerProbeSignals {
                                        paths: vec![path.clone().into()],
                                    }),
                                )
                            }
                        } else {
                            let all_probed = probe.paths.iter().all(|path| probed.contains(path));
                            let all_paths: Vec<SharedString> = probe
                                .paths
                                .iter()
                                .cloned()
                                .map(SharedString::from)
                                .collect();
                            let select_all_action: Box<dyn Action> = if all_probed {
                                Box::new(RemoveDebuggerProbeSignals { paths: all_paths })
                            } else {
                                Box::new(AddDebuggerProbeSignals { paths: all_paths })
                            };
                            let mut submenu = NativeMenu::new()
                                .menu_with_check(
                                    format!("Select All ({})", probe.paths.len()),
                                    all_probed,
                                    select_all_action,
                                )
                                .separator();
                            for path in probe.paths {
                                let is_probed = probed.contains(&path);
                                let action: Box<dyn Action> = if is_probed {
                                    Box::new(RemoveDebuggerProbeSignals {
                                        paths: vec![path.clone().into()],
                                    })
                                } else {
                                    Box::new(AddDebuggerProbeSignals {
                                        paths: vec![path.clone().into()],
                                    })
                                };
                                submenu = submenu.menu_with_check(path, is_probed, action);
                            }
                            menu.submenu("Add to Debugger", submenu)
                        }
                    } else {
                        menu
                    };
                    let menu = if read_only {
                        menu
                    } else {
                        menu.menu("Format Code", Box::new(FormatDocument))
                    };
                    let menu = if is_lucid {
                        menu.menu(
                            "Preview Generated SystemVerilog",
                            Box::new(PreviewGeneratedSystemVerilog),
                        )
                    } else {
                        menu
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
                let Some(color) = cx.theme().highlight_theme.style.editor_active_line else {
                    return Vec::new();
                };
                let state = editor_for_bands.read(cx);
                let row = state.text().offset_to_position(state.cursor()).line as usize;
                vec![(row, color)]
            }));
        let mut editor_row = div()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .on_action(cx.listener(|this, _: &ToggleLineComment, window, cx| {
                this.toggle_line_comment(window, cx);
            }))
            .when(read_only, |row| {
                row.on_action(cx.listener(|this, _: &Backspace, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_action(cx.listener(|this, _: &Delete, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_action(
                    cx.listener(|this, _: &DeleteToBeginningOfLine, window, cx| {
                        this.notify_read_only_edit_attempt(window, cx);
                    }),
                )
                .on_action(cx.listener(|this, _: &DeleteToEndOfLine, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_action(
                    cx.listener(|this, _: &DeleteToPreviousWordStart, window, cx| {
                        this.notify_read_only_edit_attempt(window, cx);
                    }),
                )
                .on_action(cx.listener(|this, _: &DeleteToNextWordEnd, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_action(cx.listener(|this, _: &Enter, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_action(cx.listener(|this, _: &Paste, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_action(cx.listener(|this, _: &Cut, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_action(cx.listener(|this, _: &Undo, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_action(cx.listener(|this, _: &Redo, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_action(cx.listener(|this, _: &IndentInline, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_action(cx.listener(|this, _: &Indent, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_action(cx.listener(|this, _: &Outdent, window, cx| {
                    this.notify_read_only_edit_attempt(window, cx);
                }))
                .on_key_down(cx.listener(
                    |this, event: &KeyDownEvent, window, cx| {
                        if is_read_only_edit_keystroke(event) {
                            cx.stop_propagation();
                            this.notify_read_only_edit_attempt(window, cx);
                        }
                    },
                ))
            })
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .capture_any_mouse_down(cx.listener(
                        |this, event: &MouseDownEvent, window, cx| {
                            if event.button != MouseButton::Left {
                                return;
                            }
                            if event.click_count > 1 {
                                this.pending_click_origin = None;
                                return;
                            }
                            let panel_id = cx.entity_id();
                            let own_origin = this
                                .editor
                                .focus_handle(cx)
                                .contains_focused(window, cx)
                                .then(|| {
                                    let state = this.editor.read(cx);
                                    NavigationLocation {
                                        file: this.file,
                                        panel_id: Some(panel_id),
                                        offset: state.cursor(),
                                        line: state.cursor_position().line as usize,
                                        explicit: true,
                                    }
                                });
                            let other_origin = this.shell.upgrade().and_then(|shell| {
                                shell.read(cx).snapshot_focused_editor_excluding(
                                    Some(panel_id),
                                    window,
                                    cx,
                                )
                            });
                            this.pending_click_origin = other_origin.or(own_origin);
                        },
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            let origin = this.pending_click_origin.take();
                            if event.click_count > 1
                                || !this.editor.focus_handle(cx).contains_focused(window, cx)
                            {
                                return;
                            }
                            let panel_id = cx.entity_id();
                            let target = {
                                let state = this.editor.read(cx);
                                NavigationLocation {
                                    file: this.file,
                                    panel_id: Some(panel_id),
                                    offset: state.cursor(),
                                    line: state.cursor_position().line as usize,
                                    explicit: true,
                                }
                            };
                            let _ = this.shell.update(cx, |shell, _| {
                                shell.record_editor_click(origin, target);
                            });
                        }),
                    )
                    .child(editor_view),
            );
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
                if this.is_read_only() {
                    this.notify_read_only_edit_attempt(window, cx);
                    return;
                }
                this.search_bar
                    .update(cx, |bar, cx| bar.open(true, window, cx));
            }))
            .on_action(cx.listener(|this, _: &ShowCodeActions, window, cx| {
                this.open_code_actions(window, cx);
            }))
            .on_action(cx.listener(|this, _: &RenameSymbol, window, cx| {
                this.open_rename_symbol(window, cx);
            }))
            .on_action(cx.listener(|this, action: &RenameSymbolAt, window, cx| {
                this.open_rename_symbol_at(action.offset, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                let closed = this
                    .search_bar
                    .update(cx, |bar, cx| bar.close(true, window, cx));
                if !closed {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, action: &FindReferencesAt, window, cx| {
                let panel = cx.entity().clone();
                let shell = this.shell.clone();
                let offset = action.offset;
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.find_references_at(panel, offset, window, cx);
                    });
                });
            }))
            .children(external_banner)
            .children(testbench_bar)
            .child(self.search_bar.clone())
            .child(editor_row)
            .children(symbol_hover)
            .children(code_actions_popover)
            .children(rename_popover)
    }
}

fn is_read_only_edit_keystroke(event: &KeyDownEvent) -> bool {
    let keystroke = &event.keystroke;
    if keystroke.modifiers.platform || keystroke.modifiers.function {
        return false;
    }
    if keystroke.modifiers.control && !keystroke.modifiers.alt {
        return false;
    }
    let Some(key_char) = keystroke.key_char.as_deref() else {
        return false;
    };
    !key_char.is_empty() && key_char.chars().any(|ch| !ch.is_control())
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

        let shell_restore = self.shell.clone();
        let shell_close = self.shell.clone();
        let restore_btn = primary_button(
            SharedString::from(format!("editor-banner-restore-deleted-{}", file.0)),
            "Restore from Editor",
            cx,
        )
        .small()
        .on_click(move |_, window, cx| {
            let shell = shell_restore.clone();
            window.defer(cx, move |_, cx| {
                let _ = shell.update(cx, |shell, cx| {
                    shell.restore_deleted_file(file, cx);
                });
            });
        });
        let close_btn = secondary_button(
            SharedString::from(format!("editor-banner-close-tab-{}", file.0)),
            "Remove from Project",
            cx,
        )
        .small()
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
                .child(restore_btn)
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
                secondary_button(("editor-run-single-test", idx), test_name, cx)
                    .small()
                    .icon(Icon::default().path("alchitry/icons/play.svg"))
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
            PanelToolbar::new("editor-testbench-bar")
                .child(
                    primary_button("editor-run-testbench-file", "Run File", cx)
                        .small()
                        .icon(Icon::default().path("alchitry/icons/play.svg"))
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
                        secondary_button("editor-view-sim-results", "View Results", cx)
                            .small()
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
