use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::Duration,
};

use alchitry_diagnostics::FileId;
use alchitry_project::Language;
use gpui_kit::{
    base::{
        StyledExt, TestSupportExt,
        input::{RopeExt as _, Search},
    },
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{
            Editor, EditorState, Input, InputEvent, InputState, TabSize, default_context_menu,
        },
        scroll::ScrollableElement,
        tooltip::Tooltip,
    },
    *,
};

use crate::{
    language::{highlight_code_block, highlighter_factory},
    panels::editor::{code_editor_style, code_gutter_style, minimal_text_edit},
    services::{
        analysis::{SvPreviewDiagnostic, SvPreviewModule, SvPreviewOutput, SvPreviewParam},
        settings::ScrollbarStyle,
    },
    ui::{
        EditorChrome, EditorSearchBar, Minimap, MinimapState, SmoothEditorScroll,
        SmoothScrollEditor, SmoothScrollExt, SmoothScrollHandle, fading_tab_close_button,
        horizontal_only_scrollbar_renderer, tab_close_button,
    },
    workspace::{SharedWorkspace, WorkspaceShell, actions::ToggleEditorLineWrap},
};

const COPIED_FEEDBACK_DURATION: Duration = Duration::from_millis(1500);
const MAX_BANNER_DIAGNOSTICS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SvPreviewStatus {
    Idle,
    Translating,
    UpToDate,
    Error,
}

pub(crate) struct SvPreviewParamEntry {
    pub(crate) meta: SvPreviewParam,
    pub(crate) input: Entity<InputState>,
    pub(crate) user_modified: bool,
    _subscription: Subscription,
}

pub(crate) struct SvPreviewPanel {
    pub(crate) shared: SharedWorkspace,
    pub(crate) source_file: Option<FileId>,
    pub(crate) follow_active: bool,
    pub(crate) editor: Entity<EditorState>,
    pub(crate) search_bar: Entity<EditorSearchBar>,
    smooth_scroll: SmoothEditorScroll,
    pub(crate) header_scroll: SmoothScrollHandle,
    param_bar_scroll: SmoothScrollHandle,
    minimap_state: Rc<RefCell<MinimapState>>,
    last_scrollbar_style: Option<ScrollbarStyle>,
    cached_char_advance: Option<(SharedString, Pixels, f64)>,
    text_revision: u64,
    pub(crate) status: SvPreviewStatus,
    pub(crate) modules: Vec<SvPreviewModule>,
    pub(crate) selected_module: Option<String>,
    pub(crate) param_entries: HashMap<String, Vec<SvPreviewParamEntry>>,
    last_good_text: HashMap<String, String>,
    pub(crate) diagnostics: Vec<SvPreviewDiagnostic>,
    pub(crate) error_message: Option<String>,
    pub(crate) copied_feedback: bool,
    copied_reset_task: Option<Task<()>>,
    request_id: u64,
    dependency_epoch: u64,
    param_epoch: u64,
    syncing_param_inputs: bool,
    last_requested_key: Option<(u64, FileId, u64, u64, u64)>,
    translation_task: Option<Task<()>>,
    shell: WeakEntity<WorkspaceShell>,
    tab_group: Option<WeakEntity<TabGroup>>,
    active_in_group: bool,
    pub(crate) title_hovered: Rc<Cell<bool>>,
}

impl EventEmitter<PanelEvent> for SvPreviewPanel {}

impl Focusable for SvPreviewPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl BasePanel for SvPreviewPanel {
    fn panel_name(&self) -> &'static str {
        "SvPreviewPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if self.active_in_group != active {
            self.active_in_group = active;
            self.notify_tab_group(cx);
        }
    }

    fn on_added_to(&mut self, group: WeakEntity<TabGroup>, _: &mut Window, _: &mut Context<Self>) {
        self.tab_group = Some(group);
    }
}

impl Panel for SvPreviewPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self
            .source_file_name()
            .map(|name| format!("SV: {name}"))
            .unwrap_or_else(|| "SystemVerilog Preview".to_owned());
        let entity_id = cx.entity_id();
        let close_visible = self.active_in_group || self.title_hovered.get();
        let shell = self.shell.clone();

        div()
            .id("sv-preview-tab-title")
            .test_support()
            .flex()
            .items_center()
            .gap(rems(0.5))
            .child(div().id("sv-preview-tab-label").test_support().child(label))
            .child(fading_tab_close_button(
                ("sv-preview-tab-close-fade", entity_id.as_u64()),
                close_visible,
                tab_close_button(("close-sv-preview-tab", entity_id.as_u64()), cx).on_click(
                    cx.listener(move |_, _, window, cx| {
                        cx.stop_propagation();
                        let shell = shell.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.close_sv_preview_panel(entity_id, window, cx);
                            });
                        });
                    }),
                ),
            ))
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl SvPreviewPanel {
    pub(crate) fn new(
        shared: SharedWorkspace,
        source_file: Option<FileId>,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("systemverilog")
                .searchable(false)
                .line_number(true)
                .folding(true)
                .indent_guides(true)
                .soft_wrap(shared.editor_line_wrap.get())
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                });
            state.set_highlighter_factory(highlighter_factory(), cx);
            state.set_highlighter("systemverilog", cx);
            state.set_readonly(true, cx);
            state
        });
        let search_bar = EditorSearchBar::new(&editor, window, cx);
        let smooth_scroll = SmoothEditorScroll::new(&editor);
        let mut panel = Self {
            shared,
            source_file,
            follow_active: true,
            editor,
            search_bar,
            smooth_scroll,
            header_scroll: SmoothScrollHandle::default(),
            param_bar_scroll: SmoothScrollHandle::default(),
            minimap_state: Rc::new(RefCell::new(MinimapState::default())),
            last_scrollbar_style: None,
            cached_char_advance: None,
            text_revision: 0,
            status: SvPreviewStatus::Idle,
            modules: Vec::new(),
            selected_module: None,
            param_entries: HashMap::new(),
            last_good_text: HashMap::new(),
            diagnostics: Vec::new(),
            error_message: None,
            copied_feedback: false,
            copied_reset_task: None,
            request_id: 0,
            dependency_epoch: 0,
            param_epoch: 0,
            syncing_param_inputs: false,
            last_requested_key: None,
            translation_task: None,
            shell,
            tab_group: None,
            active_in_group: true,
            title_hovered: Rc::new(Cell::new(false)),
        };
        panel.ensure_translation_current(window, cx);
        panel
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = &self.tab_group {
            let _ = group.update(cx, |_, cx| cx.notify());
        }
    }

    pub(crate) fn source_file_name(&self) -> Option<String> {
        let file = self.source_file?;
        self.shared
            .documents
            .borrow()
            .get(file)
            .and_then(|document| document.path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
    }

    pub(crate) fn active_module(&self) -> Option<&SvPreviewModule> {
        if let Some(selected) = &self.selected_module
            && let Some(module) = self
                .modules
                .iter()
                .find(|module| &module.lucid_name == selected)
        {
            return Some(module);
        }
        self.modules.first()
    }

    pub(crate) fn displayed_sv_text(&self) -> Option<&str> {
        let module = self.active_module()?;
        if module.param_errors.is_empty() {
            (!module.text.is_empty()).then_some(module.text.as_str())
        } else {
            self.last_good_text
                .get(&module.lucid_name)
                .map(String::as_str)
        }
    }

    pub(crate) fn set_source_file(
        &mut self,
        file: Option<FileId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.source_file == file {
            self.ensure_translation_current(window, cx);
            return;
        }
        self.source_file = file;
        self.modules.clear();
        self.selected_module = None;
        self.param_entries.clear();
        self.last_good_text.clear();
        self.param_epoch = 0;
        self.diagnostics.clear();
        self.error_message = None;
        self.copied_feedback = false;
        self.copied_reset_task = None;
        self.last_requested_key = None;
        self.translation_task = None;
        self.status = SvPreviewStatus::Idle;
        self.apply_editor_text("", false, window, cx);
        self.notify_tab_group(cx);
        self.ensure_translation_current(window, cx);
        cx.notify();
    }

    pub(crate) fn on_active_file_changed(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.follow_active {
            return;
        }
        let is_lucid = self
            .shared
            .documents
            .borrow()
            .get(file)
            .is_some_and(|document| document.language == Language::Lucid);
        if is_lucid && self.source_file != Some(file) {
            self.set_source_file(Some(file), window, cx);
        }
    }

    pub(crate) fn on_document_changed(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source_file) = self.source_file else {
            return;
        };
        if file != source_file {
            let affects_lucid = self.shared.documents.borrow().get(file).is_some_and(|doc| {
                matches!(
                    doc.language,
                    Language::Lucid
                        | Language::SystemVerilog
                        | Language::SystemVerilogHeader
                        | Language::Acf
                )
            });
            if !affects_lucid {
                return;
            }
            self.dependency_epoch = self.dependency_epoch.wrapping_add(1);
        }
        self.ensure_translation_current(window, cx);
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn on_analysis_updated(&mut self, cx: &mut Context<Self>) {
        if self.source_file.is_none() {
            return;
        }
        // Only trigger an analysis-driven refresh if we are idle or previously failed
        // due to a cross-file dependency; direct edits already trigger via `on_document_changed`.
        if matches!(self.status, SvPreviewStatus::Idle | SvPreviewStatus::Error) {
            self.dependency_epoch = self.dependency_epoch.wrapping_add(1);
            cx.notify();
        }
    }

    pub(crate) fn toggle_follow_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_active = !self.follow_active;
        let active = *self.shared.active_file.borrow();
        if self.follow_active
            && let Some(active) = active
        {
            self.on_active_file_changed(active, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn select_module(
        &mut self,
        lucid_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(module) = self
            .modules
            .iter()
            .find(|module| module.lucid_name == lucid_name)
            .cloned()
        else {
            return;
        };
        let same_module = self
            .active_module()
            .is_some_and(|current| current.lucid_name == module.lucid_name);
        self.selected_module = Some(module.lucid_name.clone());
        if !module.param_errors.is_empty() {
            self.status = SvPreviewStatus::Error;
            self.error_message = Some(module.param_errors.join("\n"));
            let fallback = self
                .last_good_text
                .get(&module.lucid_name)
                .cloned()
                .unwrap_or_default();
            self.apply_editor_text(&fallback, same_module, window, cx);
        } else {
            if self.diagnostics.is_empty() {
                self.status = SvPreviewStatus::UpToDate;
                self.error_message = None;
            }
            self.apply_editor_text(&module.text, same_module, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn copy_sv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.displayed_sv_text().map(str::to_owned) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        *self.shared.status.borrow_mut() =
            "Copied generated SystemVerilog to clipboard.".to_owned();
        self.copied_feedback = true;
        self.copied_reset_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(COPIED_FEEDBACK_DURATION)
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.copied_feedback = false;
                cx.notify();
            });
        }));
        let _ = self.shell.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    pub(crate) fn ensure_translation_current(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = *self.shared.active_file.borrow();
        if self.follow_active
            && let Some(active) = active
            && self.source_file != Some(active)
        {
            let is_lucid = self
                .shared
                .documents
                .borrow()
                .get(active)
                .is_some_and(|document| document.language == Language::Lucid);
            if is_lucid {
                self.set_source_file(Some(active), window, cx);
                return;
            }
        }

        let Some(file) = self.source_file else {
            return;
        };

        let document_info = self
            .shared
            .documents
            .borrow()
            .get(file)
            .map(|doc| (doc.revision, doc.language));

        let Some((revision, language)) = document_info else {
            self.translation_task = None;
            self.last_requested_key = None;
            self.status = SvPreviewStatus::Error;
            self.diagnostics.clear();
            self.error_message = Some("Source file is no longer in the workspace.".to_owned());
            self.notify_tab_group(cx);
            cx.notify();
            return;
        };

        if language != Language::Lucid {
            self.translation_task = None;
            self.last_requested_key = None;
            self.status = SvPreviewStatus::Error;
            self.diagnostics.clear();
            self.error_message =
                Some("SystemVerilog preview is only available for Lucid (.luc) files.".to_owned());
            cx.notify();
            return;
        }

        let generation = self.shared.generation.get();
        let key = (
            generation,
            file,
            revision,
            self.dependency_epoch,
            self.param_epoch,
        );
        if self.last_requested_key == Some(key) {
            return;
        }
        self.last_requested_key = Some(key);

        let param_overrides = self.collect_param_overrides(cx);
        let receiver = {
            let session_ref = self.shared.session.borrow();
            let Some(session) = session_ref.as_ref() else {
                self.status = SvPreviewStatus::Idle;
                return;
            };
            session
                .analysis
                .translate_preview(file, revision, param_overrides)
        };

        self.request_id = self.request_id.wrapping_add(1);
        let request_id = self.request_id;
        self.status = SvPreviewStatus::Translating;
        cx.notify();

        self.translation_task = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = receiver.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.apply_translation_result(request_id, generation, file, result, window, cx);
            });
        }));
    }

    pub(crate) fn active_param_entries(&self) -> Option<&[SvPreviewParamEntry]> {
        let active_name = &self.active_module()?.lucid_name;
        let entries = self.param_entries.get(active_name)?;
        (!entries.is_empty()).then_some(entries.as_slice())
    }

    fn collect_param_overrides(&self, cx: &App) -> HashMap<String, Vec<(String, String)>> {
        let mut overrides = HashMap::new();
        for (module_name, entries) in &self.param_entries {
            let mut pairs = Vec::new();
            for entry in entries {
                if entry.user_modified {
                    pairs.push((
                        entry.meta.name.clone(),
                        entry.input.read(cx).value().to_string(),
                    ));
                }
            }
            if !pairs.is_empty() {
                overrides.insert(module_name.clone(), pairs);
            }
        }
        overrides
    }

    fn sync_param_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.syncing_param_inputs = true;
        let mut previous_by_module = std::mem::take(&mut self.param_entries);
        let mut next_entries = HashMap::new();

        for module in &self.modules {
            if module.inlined_params.is_empty() {
                continue;
            }
            let mut existing_by_name: HashMap<String, SvPreviewParamEntry> = previous_by_module
                .remove(&module.lucid_name)
                .unwrap_or_default()
                .into_iter()
                .map(|entry| (entry.meta.name.clone(), entry))
                .collect();

            let mut entries = Vec::with_capacity(module.inlined_params.len());
            for param in &module.inlined_params {
                if let Some(mut entry) = existing_by_name.remove(&param.name) {
                    entry.meta = param.clone();
                    if !entry.user_modified {
                        let target = param.default_expr.as_deref().unwrap_or("");
                        if entry.input.read(cx).value().as_str() != target {
                            entry.input.update(cx, |state, cx| {
                                state.set_value(target.to_owned(), window, cx);
                            });
                        }
                    }
                    entries.push(entry);
                } else {
                    let placeholder = param
                        .default_expr
                        .clone()
                        .unwrap_or_else(|| "value".to_owned());
                    let initial = param.default_expr.clone().unwrap_or_default();
                    let input = cx.new(|cx| {
                        let mut state = InputState::new(window, cx).placeholder(placeholder);
                        if !initial.is_empty() {
                            state.set_value(initial, window, cx);
                        }
                        state
                    });
                    let module_name = module.lucid_name.clone();
                    let param_name = param.name.clone();
                    let subscription = cx.subscribe_in(
                        &input,
                        window,
                        move |this, input, event: &InputEvent, window, cx| {
                            if matches!(event, InputEvent::Change) {
                                this.on_param_input_changed(
                                    &module_name,
                                    &param_name,
                                    input,
                                    window,
                                    cx,
                                );
                            }
                        },
                    );
                    entries.push(SvPreviewParamEntry {
                        meta: param.clone(),
                        input,
                        user_modified: false,
                        _subscription: subscription,
                    });
                }
            }
            next_entries.insert(module.lucid_name.clone(), entries);
        }

        self.param_entries = next_entries;
        self.syncing_param_inputs = false;
    }

    fn on_param_input_changed(
        &mut self,
        module_name: &str,
        param_name: &str,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.syncing_param_inputs {
            return;
        }
        let value = input.read(cx).value().to_string();
        if let Some(entries) = self.param_entries.get_mut(module_name)
            && let Some(entry) = entries.iter_mut().find(|e| e.meta.name == param_name)
        {
            let default_value = entry.meta.default_expr.as_deref().unwrap_or("");
            entry.user_modified = value.trim() != default_value.trim();
        }
        self.param_epoch = self.param_epoch.wrapping_add(1);
        self.ensure_translation_current(window, cx);
        cx.notify();
    }

    pub(crate) fn reset_active_params(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_name) = self.active_module().map(|module| module.lucid_name.clone()) else {
            return;
        };
        let Some(entries) = self.param_entries.get_mut(&active_name) else {
            return;
        };
        self.syncing_param_inputs = true;
        for entry in entries {
            let target = entry.meta.default_expr.clone().unwrap_or_default();
            entry.input.update(cx, |state, cx| {
                state.set_value(target, window, cx);
            });
            entry.user_modified = false;
        }
        self.syncing_param_inputs = false;
        self.param_epoch = self.param_epoch.wrapping_add(1);
        self.ensure_translation_current(window, cx);
        cx.notify();
    }

    fn apply_translation_result(
        &mut self,
        request_id: u64,
        expected_generation: u64,
        file: FileId,
        result: Result<SvPreviewOutput, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.request_id != request_id
            || self.shared.generation.get() != expected_generation
            || self.source_file != Some(file)
        {
            return;
        }

        match result {
            Ok(output) => {
                if !output.diagnostics.is_empty() {
                    self.status = SvPreviewStatus::Error;
                    self.diagnostics = output.diagnostics;
                    self.error_message = None;
                } else {
                    let had_content = !self.modules.is_empty();
                    let previous_selected = self.selected_module.clone();
                    for module in &output.modules {
                        if module.param_errors.is_empty() && !module.text.is_empty() {
                            self.last_good_text
                                .insert(module.lucid_name.clone(), module.text.clone());
                        }
                    }
                    self.modules = output.modules;
                    self.diagnostics.clear();
                    self.sync_param_entries(window, cx);

                    let next_selected = previous_selected
                        .filter(|name| self.modules.iter().any(|module| &module.lucid_name == name))
                        .or_else(|| self.modules.first().map(|module| module.lucid_name.clone()));
                    let same_module = had_content && next_selected == self.selected_module;
                    self.selected_module = next_selected;

                    if let Some(active) = self.active_module().cloned() {
                        if !active.param_errors.is_empty() {
                            self.status = SvPreviewStatus::Error;
                            self.error_message = Some(active.param_errors.join("\n"));
                            if !same_module {
                                let fallback = self
                                    .last_good_text
                                    .get(&active.lucid_name)
                                    .cloned()
                                    .unwrap_or_default();
                                self.apply_editor_text(&fallback, false, window, cx);
                            }
                        } else {
                            self.status = SvPreviewStatus::UpToDate;
                            self.error_message = None;
                            self.apply_editor_text(&active.text, same_module, window, cx);
                        }
                    } else {
                        self.status = SvPreviewStatus::UpToDate;
                        self.error_message = None;
                        self.apply_editor_text("", false, window, cx);
                    }
                }
            }
            Err(error) => {
                self.status = SvPreviewStatus::Error;
                self.diagnostics.clear();
                self.error_message = Some(error);
            }
        }
        self.notify_tab_group(cx);
        cx.notify();
    }

    fn apply_editor_text(
        &mut self,
        updated_text: &str,
        preserve_scroll: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.editor.read(cx).value().to_string();
        if current == updated_text {
            return;
        }
        let edit = minimal_text_edit(&current, updated_text);
        self.editor.update(cx, |state, cx| {
            let prev_scroll = state.scroll_offset();
            let prev_scroll_y = state.scroll_y_f64();

            state.set_readonly(false, cx);
            if let Some((range, replacement)) = &edit {
                let rope = state.text().clone();
                let range_utf16 = rope.offset_to_offset_utf16(range.start)
                    ..rope.offset_to_offset_utf16(range.end);
                EntityInputHandler::replace_text_in_range(
                    state,
                    Some(range_utf16),
                    replacement,
                    window,
                    cx,
                );
            } else {
                state.set_value(updated_text.to_owned(), window, cx);
            }
            state.set_readonly(true, cx);

            if preserve_scroll {
                let effective = self
                    .smooth_scroll
                    .effective_offset(point(f64::from(f32::from(prev_scroll.x)), prev_scroll_y));
                state.set_scroll_offset(point(px(effective.x as f32), px(effective.y as f32)), cx);
                state.set_scroll_y_f64(effective.y, cx);
            } else {
                state.set_selected_range(0..0, cx);
                state.set_scroll_offset(point(px(0.), px(0.)), cx);
                state.set_scroll_y_f64(0.0, cx);
            }
        });
        if !preserve_scroll {
            self.smooth_scroll.stop();
        }
        self.text_revision = self.text_revision.wrapping_add(1);
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let source_name = self
            .source_file_name()
            .unwrap_or_else(|| "No Lucid file".to_owned());
        let sv_file_name = self
            .active_module()
            .map(|module| module.sv_file_name.clone());

        let (status_label, status_color) = match self.status {
            SvPreviewStatus::UpToDate => ("Up to date", theme.success),
            SvPreviewStatus::Translating => ("Translating", theme.primary),
            SvPreviewStatus::Error => ("Error", theme.danger),
            SvPreviewStatus::Idle => ("Idle", theme.muted_foreground),
        };

        let status_pill = div()
            .id("sv-preview-status")
            .test_support()
            .px_2()
            .py_0p5()
            .rounded_sm()
            .bg(status_color.alpha(0.14))
            .text_color(status_color)
            .text_xs()
            .font_semibold()
            .child(status_label);

        let selected_name = self.active_module().map(|module| module.lucid_name.clone());
        let module_selector = (self.modules.len() > 1).then(|| {
            let buttons: Vec<AnyElement> = self
                .modules
                .iter()
                .enumerate()
                .map(|(index, module)| {
                    let is_selected = selected_name.as_deref() == Some(module.lucid_name.as_str());
                    let module_name = module.lucid_name.clone();
                    let variant = if is_selected {
                        ButtonCustomVariant::new(cx)
                            .color(theme.primary.alpha(0.18))
                            .foreground(theme.primary)
                            .hover(theme.primary.alpha(0.24))
                            .hover_foreground(theme.primary)
                            .active(theme.primary.alpha(0.30))
                    } else {
                        ButtonCustomVariant::new(cx)
                            .color(theme.muted.alpha(0.45))
                            .foreground(theme.muted_foreground)
                            .hover(theme.muted)
                            .hover_foreground(theme.foreground)
                            .active(theme.border)
                    };
                    Button::new(("sv-preview-module", index))
                        .custom(variant)
                        .xsmall()
                        .label(module.lucid_name.clone())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_module(&module_name, window, cx);
                        }))
                        .into_any_element()
                })
                .collect();

            div()
                .id("sv-preview-module-selector")
                .test_support()
                .flex_none()
                .flex()
                .flex_nowrap()
                .items_center()
                .gap_1()
                .children(buttons)
        });

        let follow_variant = if self.follow_active {
            ButtonCustomVariant::new(cx)
                .color(theme.primary.alpha(0.18))
                .foreground(theme.primary)
                .hover(theme.primary.alpha(0.24))
                .hover_foreground(theme.primary)
                .active(theme.primary.alpha(0.30))
        } else {
            ButtonCustomVariant::new(cx)
                .color(theme.muted.alpha(0.45))
                .foreground(theme.muted_foreground)
                .hover(theme.muted)
                .hover_foreground(theme.foreground)
                .active(theme.border)
        };
        let follow_button = Button::new("sv-preview-follow-toggle")
            .custom(follow_variant)
            .small()
            .label("Follow Active Lucid File")
            .tooltip("Auto-switch preview when focusing a different .luc tab")
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_follow_active(window, cx);
            }));

        let has_sv = self.displayed_sv_text().is_some();
        let copy_label = if self.copied_feedback {
            "Copied"
        } else {
            "Copy SV"
        };
        let copy_button = Button::new("sv-preview-copy")
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(theme.muted.alpha(0.55))
                    .foreground(theme.foreground)
                    .hover(theme.muted)
                    .hover_foreground(theme.foreground)
                    .active(theme.border),
            )
            .small()
            .disabled(!has_sv)
            .label(copy_label)
            .tooltip("Copy generated SystemVerilog to clipboard")
            .on_click(cx.listener(|this, _, window, cx| {
                this.copy_sv(window, cx);
            }));

        let header_content = div()
            .id("sv-preview-header")
            .test_support()
            .flex_none()
            .min_w_full()
            .flex()
            .flex_row()
            .flex_nowrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2p5()
            .py_1()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_nowrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("sv-preview-source-file")
                            .test_support()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_sm()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .child(source_name),
                    )
                    .children(sv_file_name.map(|sv_name| {
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("→ {sv_name}"))
                    }))
                    .children(module_selector)
                    .child(status_pill.flex_none().whitespace_nowrap()),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_nowrap()
                    .items_center()
                    .gap_1p5()
                    .child(follow_button)
                    .child(copy_button),
            );

        div()
            .relative()
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .flex_row()
            .overflow_hidden()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .font_family(theme.font_family.clone())
            .child(
                div()
                    .id("sv-preview-header-scroll")
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .child(header_content)
                    .smooth_scroll(&self.header_scroll)
                    .map_vertical_wheel_to_horizontal(),
            )
            .horizontal_scrollbar(self.header_scroll.scroll_handle())
            .into_any_element()
    }

    fn render_param_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let entries = self.active_param_entries()?;
        let theme = cx.theme().clone();
        let mono_font_family = theme.mono_font_family.clone();
        let any_modified = entries.iter().any(|entry| entry.user_modified);

        let fields: Vec<AnyElement> = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let assign_op = if entry.meta.test_only { "~" } else { "=" };
                let mut detail_parts = Vec::new();
                if let Some(default_expr) = &entry.meta.default_expr {
                    if entry.meta.test_only {
                        detail_parts.push(format!("test value: {default_expr}"));
                    } else {
                        detail_parts.push(format!("default: {default_expr}"));
                    }
                } else {
                    detail_parts.push("required parameter".to_owned());
                }
                if let Some(constraint) = &entry.meta.constraint {
                    detail_parts.push(format!("constraint: {constraint}"));
                }
                let tooltip_text = detail_parts.join(" · ");
                let label_color = if entry.user_modified {
                    theme.primary
                } else {
                    theme.foreground
                };

                div()
                    .id(("sv-preview-param-field", index))
                    .test_support()
                    .flex_none()
                    .flex()
                    .flex_nowrap()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id(("sv-preview-param-label", index))
                            .flex_none()
                            .flex()
                            .flex_nowrap()
                            .items_center()
                            .gap_0p5()
                            .whitespace_nowrap()
                            .font_family(mono_font_family.clone())
                            .text_xs()
                            .tooltip(move |window, cx| {
                                Tooltip::new(tooltip_text.clone()).build(window, cx)
                            })
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(label_color)
                                    .child(entry.meta.name.clone()),
                            )
                            .child(div().text_color(theme.muted_foreground).child(assign_op)),
                    )
                    .child(
                        div()
                            .id(("sv-preview-param-input", index))
                            .test_support()
                            .flex_none()
                            .w(px(88.))
                            .font_family(mono_font_family.clone())
                            .child(Input::new(&entry.input).xsmall()),
                    )
                    .into_any_element()
            })
            .collect();

        let reset_button = any_modified.then(|| {
            Button::new("sv-preview-params-reset")
                .custom(
                    ButtonCustomVariant::new(cx)
                        .color(theme.muted.alpha(0.45))
                        .foreground(theme.muted_foreground)
                        .hover(theme.muted)
                        .hover_foreground(theme.foreground)
                        .active(theme.border),
                )
                .xsmall()
                .label("Reset")
                .tooltip("Reset preview parameters to module default/test values")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.reset_active_params(window, cx);
                }))
        });

        let param_bar_content = div()
            .id("sv-preview-param-bar")
            .test_support()
            .flex_none()
            .min_w_full()
            .flex()
            .flex_row()
            .flex_nowrap()
            .items_center()
            .gap_2()
            .px_2p5()
            .py_1()
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child("Parameters:"),
            )
            .children(fields)
            .children(reset_button);

        Some(
            div()
                .relative()
                .w_full()
                .min_w_0()
                .flex_none()
                .flex()
                .flex_row()
                .overflow_hidden()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.tab_bar)
                .font_family(theme.font_family.clone())
                .child(
                    div()
                        .id("sv-preview-param-bar-scroll")
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .overflow_x_scroll()
                        .restrict_scroll_to_axis()
                        .child(param_bar_content)
                        .smooth_scroll(&self.param_bar_scroll)
                        .map_vertical_wheel_to_horizontal(),
                )
                .horizontal_scrollbar(self.param_bar_scroll.scroll_handle())
                .into_any_element(),
        )
    }

    fn render_error_banner(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.status != SvPreviewStatus::Error
            && self.diagnostics.is_empty()
            && self.error_message.is_none()
        {
            return None;
        }
        let theme = cx.theme();
        let showing_last_good = self.displayed_sv_text().is_some();
        let heading = if showing_last_good {
            "Translation paused due to errors — showing last valid SystemVerilog"
        } else {
            "Cannot translate Lucid file due to errors"
        };

        let mut lines: Vec<String> = self
            .diagnostics
            .iter()
            .take(MAX_BANNER_DIAGNOSTICS)
            .map(|diag| {
                format!(
                    "Line {}:{} [{}] {}",
                    diag.line, diag.column, diag.code, diag.message
                )
            })
            .collect();
        if self.diagnostics.len() > MAX_BANNER_DIAGNOSTICS {
            lines.push(format!(
                "+ {} more error(s)",
                self.diagnostics.len() - MAX_BANNER_DIAGNOSTICS
            ));
        }
        if let Some(error) = &self.error_message {
            for line in error.lines() {
                if !line.trim().is_empty() {
                    lines.push(line.to_owned());
                }
            }
        }

        Some(
            div()
                .id("sv-preview-error-banner")
                .test_support()
                .flex_none()
                .flex()
                .flex_col()
                .gap_0p5()
                .px_3()
                .py_1p5()
                .bg(theme.danger.alpha(0.10))
                .border_b_1()
                .border_color(theme.danger.alpha(0.35))
                .font_family(theme.font_family.clone())
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.danger)
                        .child(heading),
                )
                .children(
                    lines
                        .into_iter()
                        .map(|line| div().text_xs().text_color(theme.foreground).child(line)),
                )
                .into_any_element(),
        )
    }
}

impl Render for SvPreviewPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_translation_current(window, cx);

        let scrollbar_style = self.shared.editor_scrollbar.get();
        if self.last_scrollbar_style != Some(scrollbar_style) {
            self.last_scrollbar_style = Some(scrollbar_style);
            let scrollbar_renderer = (scrollbar_style == ScrollbarStyle::Minimap)
                .then(horizontal_only_scrollbar_renderer);
            self.editor.update(cx, |state, _| {
                state.set_scrollbar_renderer(scrollbar_renderer)
            });
        }

        let entity_id = cx.entity_id().as_u64();
        let mono_font_family = cx.theme().mono_font_family.clone();
        let mono_font_size = cx.theme().mono_font_size;
        let editor_background = cx
            .theme()
            .highlight_theme
            .style
            .editor_background
            .unwrap_or(cx.theme().background);
        let menu_editor = self.editor.downgrade();
        let line_wrap = self.shared.editor_line_wrap.clone();

        let header = self.render_header(cx);
        let param_bar = self.render_param_bar(cx);
        let error_banner = self.render_error_banner(cx);

        let content: AnyElement = if self.displayed_sv_text().is_some() {
            let (minimap, minimap_width) = if scrollbar_style == ScrollbarStyle::Minimap {
                let foreground = cx.theme().foreground;
                let source = self.minimap_state.borrow_mut().ensure_source(
                    self.text_revision,
                    foreground,
                    || {
                        let text = self.editor.read(cx).value().to_string();
                        let spans = highlight_code_block("systemverilog", &text)
                            .into_iter()
                            .map(|(range, style)| (range, style.color.unwrap_or(foreground)))
                            .collect::<Vec<_>>();
                        (text, spans)
                    },
                );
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
                let panel = cx.weak_entity();
                let on_hover_change = Rc::new(move |cx: &mut App| {
                    let _ = panel.update(cx, |_, cx| cx.notify());
                });
                let minimap = Minimap::new(
                    ("sv-preview-minimap", entity_id),
                    &self.smooth_scroll,
                    source,
                    char_advance,
                    Rc::new(Vec::new()),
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
            let editor_view = SmoothScrollEditor::new(
                ("sv-preview-smooth-scroll-inner", entity_id),
                &self.smooth_scroll,
                Editor::new(&self.editor)
                    .gutter_style(code_gutter_style(cx))
                    .aria_label("Generated SystemVerilog preview")
                    .size_full()
                    .bordered(false)
                    .rounded_none()
                    .appearance(false)
                    .readonly(true)
                    .context_menu(move |menu, _, cx| {
                        let menu = match menu_editor.upgrade() {
                            Some(editor) => default_context_menu(
                                menu,
                                editor.read(cx).context_menu_capabilities(),
                            )
                            .separator(),
                            None => menu,
                        };
                        menu.menu_with_check(
                            "Wrap Lines",
                            line_wrap.get(),
                            Box::new(ToggleEditorLineWrap),
                        )
                    }),
            );
            let editor_chrome = EditorChrome::new(&self.editor, &self.smooth_scroll, editor_view)
                .editor_style(Rc::new(code_editor_style));
            let mut editor_row = div()
                .flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(div().flex_1().min_w_0().h_full().child(editor_chrome));
            if let (Some(minimap), Some(width)) = (minimap, minimap_width) {
                editor_row = editor_row.child(
                    div()
                        .id("sv-preview-minimap")
                        .test_support()
                        .w(width)
                        .flex_none()
                        .h_full()
                        .child(minimap),
                );
            }
            editor_row.into_any_element()
        } else {
            let empty_message = match self.status {
                SvPreviewStatus::Translating => "Translating Lucid to SystemVerilog…",
                SvPreviewStatus::Error => {
                    "Fix the errors above to generate SystemVerilog for this file."
                }
                SvPreviewStatus::UpToDate => "No Lucid modules or globals defined in this file.",
                SvPreviewStatus::Idle => {
                    "Open a Lucid (.luc) file to preview generated SystemVerilog."
                }
            };
            div()
                .id("sv-preview-empty-state")
                .test_support()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .font_family(cx.theme().font_family.clone())
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(empty_message)
                .into_any_element()
        };

        div()
            .id(("sv-preview-panel", entity_id))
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
            .child(header)
            .children(param_bar)
            .children(error_banner)
            .child(self.search_bar.clone())
            .child(content)
    }
}
