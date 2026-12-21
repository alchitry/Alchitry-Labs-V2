mod shortcuts_tab;
mod toolchain_tab;
mod tools_tab;

use std::collections::BTreeMap;

use gpui_kit::{
    base::TestSupportExt,
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        input::{InputEvent, InputState},
    },
    *,
};
use rfd::AsyncFileDialog;

use crate::{
    services::{
        settings::{ScrollbarStyle, ThemeMode, ToolSettings, clean_input_path},
        toolchain::{
            ToolchainAction, ToolchainEvent, ToolchainManager, ToolchainProgress, ToolchainSnapshot,
        },
    },
    ui::{
        PathField, SmoothScrollHandle, TreeItem, TreeView, TreeViewState, dialog_footer,
        path_input_state, smooth_vertical_scroll_region,
    },
    workspace::{
        WorkspaceShell,
        shortcuts::{
            ShortcutSpec, canonicalize_recorded_keystroke, set_shortcut_override, shortcut_by_id,
        },
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum SettingsSection {
    Vivado,
    IceCube,
    OpenSource,
    UserLibrary,
    LineWrap,
    Scrollbars,
    Theme,
    Shortcuts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum SettingsGroup {
    Toolchains,
    Library,
    Editor,
    Appearance,
    Keyboard,
}

impl SettingsGroup {
    fn key(self) -> &'static str {
        match self {
            Self::Toolchains => "settings-group-toolchains",
            Self::Library => "settings-group-library",
            Self::Editor => "settings-group-editor",
            Self::Appearance => "settings-group-appearance",
            Self::Keyboard => "settings-group-keyboard",
        }
    }
}

pub(crate) struct SettingsWindow {
    shell: WeakEntity<WorkspaceShell>,
    main_window: AnyWindowHandle,
    focus_handle: FocusHandle,
    content_scroll: SmoothScrollHandle,
    base_settings: ToolSettings,
    selected_section: SettingsSection,
    tree_state: TreeViewState,
    vivado_path_input: Entity<InputState>,
    icecube_path_input: Entity<InputState>,
    icecube_license_input: Entity<InputState>,
    user_library_path_input: Entity<InputState>,
    shortcut_search_input: Entity<InputState>,
    editor_line_wrap: bool,
    build_log_line_wrap: bool,
    editor_scrollbar: ScrollbarStyle,
    build_log_scrollbar: ScrollbarStyle,
    theme: ThemeMode,
    shortcuts: BTreeMap<String, Option<String>>,
    recording_shortcut: Option<&'static str>,
    recording_error: Option<String>,
    _shortcut_search_subscription: Subscription,
    _shortcut_keystroke_interceptor: Subscription,
    cu_open_source_build: bool,
    au_pt_open_source_build: bool,
    toolchain_manager: ToolchainManager,
    toolchain_snapshot: ToolchainSnapshot,
    toolchain_busy: bool,
    toolchain_progress: Option<ToolchainProgress>,
    toolchain_message: Option<String>,
    toolchain_error: Option<String>,
    error: Option<String>,
    browse_pending: bool,
}

impl SettingsWindow {
    pub(crate) fn new(
        shell: WeakEntity<WorkspaceShell>,
        main_window: AnyWindowHandle,
        settings: ToolSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_toolchain(
            shell,
            main_window,
            settings,
            ToolchainManager::new(),
            window,
            cx,
        )
    }

    pub(crate) fn new_with_toolchain(
        shell: WeakEntity<WorkspaceShell>,
        main_window: AnyWindowHandle,
        settings: ToolSettings,
        toolchain_manager: ToolchainManager,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let vivado_path_input = path_input_state(
            settings.vivado_path.as_deref(),
            "Auto-detect or PATH (e.g. /opt/Xilinx/2025.2/Vivado)",
            window,
            cx,
        );
        let icecube_path_input = path_input_state(
            settings.icecube_path.as_deref(),
            "Auto-detect (e.g. /opt/lattice/iCEcube2.2020.12)",
            window,
            cx,
        );
        let icecube_license_input = path_input_state(
            settings.icecube_license.as_deref(),
            "Path to license.dat (or LM_LICENSE_FILE)",
            window,
            cx,
        );
        let user_library_path_input = path_input_state(
            settings.user_library_path.as_deref(),
            "Optional folder containing custom components (e.g. ~/alchitry-library)",
            window,
            cx,
        );
        let shortcut_search_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Search shortcuts by name or key…"));
        let shortcut_search_subscription =
            cx.subscribe(&shortcut_search_input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change | InputEvent::Focus) {
                    this.recording_shortcut = None;
                    this.recording_error = None;
                    cx.notify();
                }
            });
        let settings_window_id = window.window_handle().window_id();
        let settings_entity_for_keys = cx.entity().downgrade();
        let shortcut_keystroke_interceptor =
            cx.intercept_keystrokes(move |event, event_window, cx| {
                if event_window.window_handle().window_id() != settings_window_id {
                    return;
                }
                let handled = settings_entity_for_keys
                    .update(cx, |settings, cx| {
                        settings.handle_recorded_keystroke(&event.keystroke, cx)
                    })
                    .unwrap_or(false);
                if handled {
                    cx.stop_propagation();
                }
            });
        let toolchain_snapshot = toolchain_manager.snapshot();
        let toolchain_events = toolchain_manager.events();
        let settings_entity = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while let Ok(event) = toolchain_events.recv().await {
                let _ = settings_entity.update(cx, |settings, cx| {
                    settings.handle_toolchain_event(event, cx);
                });
            }
        })
        .detach();
        let mut window = Self {
            shell,
            main_window,
            focus_handle: cx.focus_handle(),
            content_scroll: SmoothScrollHandle::default(),
            base_settings: settings.clone(),
            selected_section: SettingsSection::Vivado,
            tree_state: TreeViewState::default(),
            vivado_path_input,
            icecube_path_input,
            icecube_license_input,
            user_library_path_input,
            shortcut_search_input,
            editor_line_wrap: settings.editor_line_wrap,
            build_log_line_wrap: settings.build_log_line_wrap,
            editor_scrollbar: settings.editor_scrollbar,
            build_log_scrollbar: settings.build_log_scrollbar,
            theme: settings.theme,
            shortcuts: settings.shortcuts,
            recording_shortcut: None,
            recording_error: None,
            _shortcut_search_subscription: shortcut_search_subscription,
            _shortcut_keystroke_interceptor: shortcut_keystroke_interceptor,
            cu_open_source_build: settings.cu_open_source_build,
            au_pt_open_source_build: settings.au_pt_open_source_build,
            toolchain_manager,
            toolchain_snapshot,
            toolchain_busy: false,
            toolchain_progress: None,
            toolchain_message: None,
            toolchain_error: None,
            error: None,
            browse_pending: false,
        };
        window.sync_backend_availability();
        window
    }

    fn sync_backend_availability(&mut self) {
        if self
            .toolchain_snapshot
            .cu_backend_disabled_reason()
            .is_some()
        {
            self.cu_open_source_build = false;
        }
        if self
            .toolchain_snapshot
            .au_pt_backend_disabled_reason()
            .is_some()
        {
            self.au_pt_open_source_build = false;
        }
    }

    fn select_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        self.selected_section = section;
        self.recording_shortcut = None;
        self.recording_error = None;
        self.content_scroll.reset_to_origin();
        self.error = None;
        cx.notify();
    }

    fn toggle_record_shortcut(
        &mut self,
        shortcut_id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.recording_shortcut == Some(shortcut_id) {
            self.recording_shortcut = None;
        } else {
            self.recording_shortcut = Some(shortcut_id);
            self.focus_handle.focus(window, cx);
        }
        self.recording_error = None;
        self.error = None;
        cx.notify();
    }

    fn clear_shortcut(&mut self, spec: &'static ShortcutSpec, cx: &mut Context<Self>) {
        let os = cx.platform_info().os;
        set_shortcut_override(&mut self.shortcuts, spec, None, os);
        self.recording_shortcut = None;
        self.recording_error = None;
        self.error = None;
        cx.notify();
    }

    fn reset_shortcut(&mut self, spec: &'static ShortcutSpec, cx: &mut Context<Self>) {
        self.shortcuts.remove(spec.id);
        self.recording_shortcut = None;
        self.recording_error = None;
        self.error = None;
        cx.notify();
    }

    fn reset_all_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.shortcuts.clear();
        self.recording_shortcut = None;
        self.recording_error = None;
        self.error = None;
        cx.notify();
    }

    fn handle_recorded_keystroke(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(shortcut_id) = self.recording_shortcut else {
            return false;
        };
        if keystroke.key.is_empty() || keystroke.is_modifier_key() {
            return true;
        }
        if keystroke.key == "escape" && !keystroke.modifiers.modified() {
            self.recording_shortcut = None;
            self.recording_error = None;
            cx.notify();
            return true;
        }
        let os = cx.platform_info().os;
        match canonicalize_recorded_keystroke(keystroke, os) {
            Ok(canonical) => {
                if let Some(spec) = shortcut_by_id(shortcut_id) {
                    set_shortcut_override(&mut self.shortcuts, spec, Some(canonical), os);
                }
                self.recording_shortcut = None;
                self.recording_error = None;
                self.error = None;
            }
            Err(message) => {
                self.recording_error = Some(message);
            }
        }
        cx.notify();
        true
    }

    #[cfg(test)]
    pub(crate) fn is_toolchain_busy(&self) -> bool {
        self.toolchain_busy
    }

    fn start_toolchain_action(&mut self, action: ToolchainAction, cx: &mut Context<Self>) {
        if self.toolchain_busy {
            return;
        }
        match self.toolchain_manager.start(action) {
            Ok(()) => {
                self.toolchain_busy = true;
                self.toolchain_progress = None;
                self.toolchain_message = None;
                self.toolchain_error = None;
            }
            Err(error) => self.toolchain_error = Some(error),
        }
        cx.notify();
    }

    fn cancel_toolchain_action(&mut self, cx: &mut Context<Self>) {
        if self.toolchain_busy {
            self.toolchain_manager.cancel();
            self.toolchain_message = Some("Cancellation requested…".to_owned());
            cx.notify();
        }
    }

    fn handle_toolchain_event(&mut self, event: ToolchainEvent, cx: &mut Context<Self>) {
        match event {
            ToolchainEvent::Progress(progress) => {
                let mut current = self.toolchain_progress.take().unwrap_or(ToolchainProgress {
                    stage: None,
                    bytes_done: None,
                    bytes_total: None,
                    log: None,
                });
                if progress.stage.is_some() {
                    current.stage = progress.stage;
                }
                if progress.bytes_done.is_some() {
                    current.bytes_done = progress.bytes_done;
                    current.bytes_total = progress.bytes_total;
                }
                if progress.log.is_some() {
                    current.log = progress.log;
                }
                self.toolchain_progress = Some(current);
            }
            ToolchainEvent::Completed { message, snapshot } => {
                self.toolchain_manager.finish_operation();
                self.toolchain_snapshot = snapshot;
                self.sync_backend_availability();
                self.toolchain_busy = false;
                self.toolchain_progress = None;
                self.toolchain_message = Some(message);
                self.toolchain_error = None;
            }
            ToolchainEvent::Failed { message, snapshot } => {
                self.toolchain_manager.finish_operation();
                self.toolchain_snapshot = snapshot;
                self.sync_backend_availability();
                self.toolchain_busy = false;
                self.toolchain_progress = None;
                self.toolchain_error = Some(message);
            }
        }
        cx.notify();
    }

    fn toggle_group(&mut self, group: SettingsGroup, cx: &mut Context<Self>) {
        self.tree_state.toggle(group.key());
        cx.notify();
    }

    fn clear_field(
        &mut self,
        input: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        input.update(cx, |state, cx| state.set_value("", window, cx));
        self.error = None;
        cx.notify();
    }

    fn browse_folder(
        &mut self,
        title: &'static str,
        target: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browse(title, target, None, false, window, cx);
    }

    fn browse_file(
        &mut self,
        title: &'static str,
        filter: Option<(&'static str, &'static [&'static str])>,
        target: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browse(title, target, filter, true, window, cx);
    }

    fn browse(
        &mut self,
        title: &'static str,
        target: Entity<InputState>,
        filter: Option<(&'static str, &'static [&'static str])>,
        pick_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.browse_pending {
            return;
        }
        self.browse_pending = true;
        cx.spawn_in(window, async move |this, cx| {
            let path = if pick_file {
                let mut dialog = AsyncFileDialog::new().set_title(title);
                if let Some((label, extensions)) = filter {
                    dialog = dialog.add_filter(label, extensions);
                }
                dialog
                    .pick_file()
                    .await
                    .map(|file| file.path().to_string_lossy().into_owned())
            } else {
                AsyncFileDialog::new()
                    .set_title(title)
                    .pick_folder()
                    .await
                    .map(|folder| folder.path().to_string_lossy().into_owned())
            };
            let _ = this.update_in(cx, |settings, window, cx| {
                settings.browse_pending = false;
                if let Some(path) = path {
                    target.update(cx, |state, cx| state.set_value(path, window, cx));
                    settings.error = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording_shortcut = None;
        self.recording_error = None;
        let updated = ToolSettings {
            vivado_path: clean_input_path(&self.vivado_path_input.read(cx).value()),
            icecube_path: clean_input_path(&self.icecube_path_input.read(cx).value()),
            icecube_license: clean_input_path(&self.icecube_license_input.read(cx).value()),
            user_library_path: clean_input_path(&self.user_library_path_input.read(cx).value()),
            cu_open_source_build: self.cu_open_source_build,
            au_pt_open_source_build: self.au_pt_open_source_build,
            editor_line_wrap: self.editor_line_wrap,
            build_log_line_wrap: self.build_log_line_wrap,
            editor_scrollbar: self.editor_scrollbar,
            build_log_scrollbar: self.build_log_scrollbar,
            theme: self.theme,
            shortcuts: self.shortcuts.clone(),
            ..self.base_settings.clone()
        };
        let shell = self.shell.clone();
        match self.main_window.update(cx, |_, main_window, cx| {
            shell.update(cx, |shell, cx| {
                shell.apply_settings(updated, main_window, cx)
            })
        }) {
            Ok(Ok(Ok(()))) => window.remove_window(),
            Ok(Ok(Err(error))) => {
                self.error = Some(error);
                cx.notify();
            }
            Ok(Err(error)) | Err(error) => {
                self.error = Some(format!("Could not save settings: {error}"));
                cx.notify();
            }
        }
    }

    fn section_tree_item(&self, section: SettingsSection, label: &'static str) -> TreeItem<Self> {
        let selected = self.selected_section == section;
        let id = match section {
            SettingsSection::Vivado => "settings-section-vivado",
            SettingsSection::IceCube => "settings-section-icecube",
            SettingsSection::OpenSource => "settings-section-open-source",
            SettingsSection::UserLibrary => "settings-section-user-library",
            SettingsSection::LineWrap => "settings-section-line-wrap",
            SettingsSection::Scrollbars => "settings-section-scrollbars",
            SettingsSection::Theme => "settings-section-theme",
            SettingsSection::Shortcuts => "settings-section-shortcuts",
        };
        TreeItem::leaf(id, id, label)
            .no_icon()
            .selected(selected)
            .on_click(move |this: &mut SettingsWindow, _, _, cx| {
                this.select_section(section, cx);
            })
    }

    fn render_tree_group(
        &self,
        group: SettingsGroup,
        title: &'static str,
        children: Vec<TreeItem<Self>>,
    ) -> TreeItem<Self> {
        TreeItem::branch(group.key(), group.key(), title)
            .no_icon()
            .bold(true)
            .on_click(move |this: &mut SettingsWindow, _, _, cx| this.toggle_group(group, cx))
            .children(children)
    }

    fn tree_state_mut(&mut self) -> &mut TreeViewState {
        &mut self.tree_state
    }

    fn render_toolchains_tree(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tree = TreeView::new(
            "settings-tree",
            vec![
                self.render_tree_group(
                    SettingsGroup::Toolchains,
                    "Toolchains",
                    vec![
                        self.section_tree_item(SettingsSection::Vivado, "Vivado"),
                        self.section_tree_item(SettingsSection::IceCube, "iCEcube2"),
                        self.section_tree_item(
                            SettingsSection::OpenSource,
                            "Open Source Toolchain",
                        ),
                    ],
                ),
                self.render_tree_group(
                    SettingsGroup::Library,
                    "Library",
                    vec![self.section_tree_item(SettingsSection::UserLibrary, "User Library")],
                ),
                self.render_tree_group(
                    SettingsGroup::Editor,
                    "Editor",
                    vec![
                        self.section_tree_item(SettingsSection::LineWrap, "Line Wrapping"),
                        self.section_tree_item(SettingsSection::Scrollbars, "Scroll Bars"),
                    ],
                ),
                self.render_tree_group(
                    SettingsGroup::Appearance,
                    "Appearance",
                    vec![self.section_tree_item(SettingsSection::Theme, "Theme")],
                ),
                self.render_tree_group(
                    SettingsGroup::Keyboard,
                    "Keyboard",
                    vec![self.section_tree_item(SettingsSection::Shortcuts, "Shortcuts")],
                ),
            ],
            Self::tree_state_mut,
        )
        .indent_step(0.0)
        .render(&self.tree_state, window, cx);
        div().p_2().text_sm().child(tree)
    }

    fn section_title(&self) -> &'static str {
        match self.selected_section {
            SettingsSection::Vivado => "Vivado",
            SettingsSection::IceCube => "iCEcube2",
            SettingsSection::OpenSource => "Open Source Toolchain",
            SettingsSection::UserLibrary => "User Library",
            SettingsSection::LineWrap => "Line Wrapping",
            SettingsSection::Scrollbars => "Scroll Bars",
            SettingsSection::Theme => "Theme",
            SettingsSection::Shortcuts => "Shortcuts",
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_path_setting_row(
        &self,
        label: &'static str,
        input_id: &'static str,
        input_state: &Entity<InputState>,
        browse_id: &'static str,
        clear_id: &'static str,
        status_ok: bool,
        status_text: String,
        on_browse: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let input_for_clear = input_state.clone();
        PathField::new(input_id, input_state)
            .label(label)
            .browse_button(browse_id, false, on_browse)
            .clear_button(
                clear_id,
                cx.listener(move |this, _, window, cx| {
                    this.clear_field(input_for_clear.clone(), window, cx)
                }),
            )
            .small_buttons(true)
            .status(status_text, status_ok)
            .render(cx)
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("settings-navigation")
                            .w(px(208.))
                            .flex_shrink_0()
                            .border_r_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().tab_active)
                            .child(self.render_toolchains_tree(window, cx)),
                    )
                    .child(
                        div()
                            .id("settings-content")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(
                                smooth_vertical_scroll_region(
                                    "settings-scroll-region",
                                    "settings-form-scroll",
                                    &self.content_scroll,
                                    self.render_settings_form(cx),
                                )
                                .flex_1()
                                .min_h_0()
                                .test_support(),
                            )
                            .child(
                                dialog_footer(cx)
                                    .child(
                                        Button::new("cancel-settings")
                                            .outline()
                                            .label("Cancel")
                                            .on_click(cx.listener(|_, _, window, _| {
                                                window.remove_window();
                                            })),
                                    )
                                    .child(
                                        Button::new("save-settings")
                                            .primary()
                                            .label("Save")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save(window, cx)
                                            })),
                                    ),
                            ),
                    ),
            )
    }
}
