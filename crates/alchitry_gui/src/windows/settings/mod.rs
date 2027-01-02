mod shortcuts_tab;
mod toolchain_tab;
mod tools_tab;

use std::{collections::BTreeMap, path::PathBuf};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_build::BuildTimingStrategy;
use alchitry_project::default_board_bitstream_xdc;

use gpui_kit::{
    base::TestSupportExt,
    component::{
        ActiveTheme,
        input::{EditorState, InputEvent, InputState, TabSize},
        slider::{SliderEvent, SliderState, SliderValue},
    },
    prelude::FluentBuilder,
    *,
};
use rfd::AsyncFileDialog;

use crate::{
    language::highlighter_factory,
    services::{
        settings::{
            FailedTimingLoadBehavior, KeymapPreset, ScrollbarStyle, StaleBuildBehavior, ThemeMode,
            ToolSettings, clean_input_path,
        },
        toolchain::{
            PackageId, ToolchainAction, ToolchainEvent, ToolchainManager, ToolchainProgress,
            ToolchainSnapshot,
        },
    },
    theme::{
        DEFAULT_EDITOR_FONT_SIZE, DEFAULT_UI_SCALE, MAX_EDITOR_FONT_SIZE, MAX_UI_SCALE,
        MIN_EDITOR_FONT_SIZE, MIN_UI_SCALE, clamp_editor_font_size, clamp_ui_scale,
    },
    ui::{
        AlchitryDialogOptions, ConfirmationDialog, ConfirmationPrompt, PathField,
        SmoothEditorScroll, SmoothScrollHandle, TreeItem, TreeView, TreeViewState, dialog_footer,
        modal_backdrop, open_alchitry_dialog, path_input_state, primary_button, secondary_button,
        smooth_vertical_scroll_region,
    },
    workspace::{
        WorkspaceShell,
        shortcuts::{
            ShortcutSpec, canonicalize_recorded_keystroke, set_shortcut_override, shortcut_by_id,
        },
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SettingsSection {
    Theme,
    UiScale,
    Scrollbars,
    UiOptions,
    EditorTextSize,
    LineWrap,
    Formatting,
    Shortcuts,
    OpenSource,
    Vivado,
    IceCube,
    StaleBuild,
    Timing,
    UserLibrary,
    Bitstream,
    Telemetry,
}

pub(super) struct ProjectBitstreamState {
    pub(super) project_path: PathBuf,
    pub(super) board: Board,
    pub(super) initial: String,
    pub(super) editor: Entity<EditorState>,
    pub(super) smooth_scroll: SmoothEditorScroll,
    _subscription: Subscription,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum SettingsGroup {
    Appearance,
    Editor,
    Toolchains,
    BuildAndLibrary,
    Project,
    Privacy,
}

impl SettingsGroup {
    fn key(self) -> &'static str {
        match self {
            Self::Appearance => "settings-group-appearance",
            Self::Editor => "settings-group-editor",
            Self::Toolchains => "settings-group-toolchains",
            Self::BuildAndLibrary => "settings-group-build-and-library",
            Self::Project => "settings-group-project",
            Self::Privacy => "settings-group-privacy",
        }
    }
}

#[derive(Clone)]
enum SettingsHost {
    Labs(WeakEntity<WorkspaceShell>),
    Loader(WeakEntity<crate::windows::LoaderWindow>),
}

pub(crate) struct SettingsWindow {
    host: SettingsHost,
    main_window: AnyWindowHandle,
    focus_handle: FocusHandle,
    nav_scroll: SmoothScrollHandle,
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
    sv_indent_spaces: usize,
    theme: ThemeMode,
    ui_scale: f32,
    ui_scale_slider: Entity<SliderState>,
    ui_scale_input: Entity<InputState>,
    editor_font_size: f32,
    editor_font_size_slider: Entity<SliderState>,
    editor_font_size_input: Entity<InputState>,
    syncing_numeric_inputs: bool,
    _ui_scale_slider_subscription: Subscription,
    _ui_scale_input_subscription: Subscription,
    _editor_font_size_slider_subscription: Subscription,
    _editor_font_size_input_subscription: Subscription,
    keymap: KeymapPreset,
    shortcuts: BTreeMap<String, Option<String>>,
    recording_shortcut: Option<&'static str>,
    recording_error: Option<String>,
    _shortcut_search_subscription: Subscription,
    _shortcut_keystroke_interceptor: Subscription,
    stale_build_behavior: StaleBuildBehavior,
    pub(super) failed_timing_load_behavior: FailedTimingLoadBehavior,
    pub(super) always_save_vivado_checkpoint: bool,
    pub(super) build_timing_strategy: BuildTimingStrategy,
    pub(super) show_fps: bool,
    pub(super) send_analytics: Option<bool>,
    pub(super) send_crash_reports: Option<bool>,
    pub(super) project_bitstream: Option<ProjectBitstreamState>,
    toolchain_manager: ToolchainManager,
    toolchain_snapshot: ToolchainSnapshot,
    toolchain_busy: bool,
    toolchain_progress: Option<ToolchainProgress>,
    toolchain_message: Option<String>,
    toolchain_error: Option<String>,
    pub(crate) confirm_dialog: Option<AnyWindowHandle>,
    confirm_dialog_pending: bool,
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

    pub(crate) fn with_initial_section(mut self, section: SettingsSection) -> Self {
        self.selected_section = section;
        self
    }

    pub(crate) fn new_for_loader(
        loader: WeakEntity<crate::windows::LoaderWindow>,
        main_window: AnyWindowHandle,
        settings: ToolSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_host_and_toolchain(
            SettingsHost::Loader(loader),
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
        Self::new_with_host_and_toolchain(
            SettingsHost::Labs(shell),
            main_window,
            settings,
            toolchain_manager,
            window,
            cx,
        )
    }

    fn new_with_host_and_toolchain(
        host: SettingsHost,
        main_window: AnyWindowHandle,
        settings: ToolSettings,
        mut toolchain_manager: ToolchainManager,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        toolchain_manager.attach_executor(cx.background_executor().clone());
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
        let ui_scale = clamp_ui_scale(settings.ui_scale);
        let ui_scale_percent = (ui_scale * 100.0).round();
        let ui_scale_slider = cx.new(|_| {
            SliderState::new()
                .min(MIN_UI_SCALE * 100.0)
                .max(MAX_UI_SCALE * 100.0)
                .step(5.0)
                .default_value(ui_scale_percent)
        });
        let ui_scale_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(format_ui_scale_percent(ui_scale))
                .min(f64::from(MIN_UI_SCALE * 100.0))
                .max(f64::from(MAX_UI_SCALE * 100.0))
                .step(5.0)
        });
        let editor_font_size = clamp_editor_font_size(settings.editor_font_size);
        let editor_font_size_slider = cx.new(|_| {
            SliderState::new()
                .min(MIN_EDITOR_FONT_SIZE)
                .max(MAX_EDITOR_FONT_SIZE)
                .step(1.0)
                .default_value(editor_font_size)
        });
        let editor_font_size_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(format_editor_font_size(editor_font_size))
                .min(f64::from(MIN_EDITOR_FONT_SIZE))
                .max(f64::from(MAX_EDITOR_FONT_SIZE))
                .step(1.0)
        });
        let ui_scale_slider_subscription = cx.subscribe_in(
            &ui_scale_slider,
            window,
            |this, _, event: &SliderEvent, window, cx| {
                let (SliderEvent::Change(SliderValue::Single(percent))
                | SliderEvent::Release(SliderValue::Single(percent))) = *event
                else {
                    return;
                };
                this.set_ui_scale_percent(percent, false, true, window, cx);
            },
        );
        let ui_scale_input_subscription = cx.subscribe_in(
            &ui_scale_input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if this.syncing_numeric_inputs {
                    return;
                }
                if matches!(
                    event,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let raw = input.read(cx).value();
                    if let Ok(percent) = raw.trim().parse::<f32>()
                        && percent.is_finite()
                        && (MIN_UI_SCALE * 100.0..=MAX_UI_SCALE * 100.0).contains(&percent)
                    {
                        this.set_ui_scale_percent(percent, true, false, window, cx);
                    }
                }
            },
        );
        let editor_font_size_slider_subscription = cx.subscribe_in(
            &editor_font_size_slider,
            window,
            |this, _, event: &SliderEvent, window, cx| {
                let (SliderEvent::Change(SliderValue::Single(size))
                | SliderEvent::Release(SliderValue::Single(size))) = *event
                else {
                    return;
                };
                this.set_editor_font_size(size, false, true, window, cx);
            },
        );
        let editor_font_size_input_subscription = cx.subscribe_in(
            &editor_font_size_input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if this.syncing_numeric_inputs {
                    return;
                }
                if matches!(
                    event,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let raw = input.read(cx).value();
                    if let Ok(size) = raw.trim().parse::<f32>()
                        && size.is_finite()
                        && (MIN_EDITOR_FONT_SIZE..=MAX_EDITOR_FONT_SIZE).contains(&size)
                    {
                        this.set_editor_font_size(size, true, false, window, cx);
                    }
                }
            },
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
                let (blocked, confirm_dialog) = settings_entity_for_keys
                    .update(cx, |settings, _| {
                        (settings.confirm_modal_blocked(), settings.confirm_dialog)
                    })
                    .unwrap_or_default();
                if blocked {
                    cx.stop_propagation();
                    if let Some(confirm_dialog) = confirm_dialog {
                        let _ = confirm_dialog.update(cx, |_, window, _| window.activate_window());
                    }
                    return;
                }
                let handled = settings_entity_for_keys
                    .update(cx, |settings, cx| {
                        settings.handle_recorded_keystroke(&event.keystroke, cx)
                    })
                    .unwrap_or(false);
                if handled {
                    cx.stop_propagation();
                } else if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                    cx.stop_propagation();
                    event_window.remove_window();
                }
            });
        cx.on_release(|settings: &mut SettingsWindow, cx| {
            if let Some(confirm_dialog) = settings.confirm_dialog.take() {
                cx.defer(move |cx| {
                    let _ = confirm_dialog.update(cx, |_, window, _| window.remove_window());
                });
            }
        })
        .detach();
        let project_bitstream = match &host {
            SettingsHost::Labs(shell) => shell.upgrade(),
            SettingsHost::Loader(_) => None,
        }
        .and_then(|shell| {
            let shell = shell.read(cx);
            let session = shell.shared.session.borrow();
            let info = &session.as_ref()?.info;
            let board = info.board?;
            if board.family() != FpgaFamily::Artix7 {
                return None;
            }
            let xdc = info
                .bitstream_xdc
                .clone()
                .unwrap_or_else(|| default_board_bitstream_xdc(board));
            Some((info.path.clone(), board, xdc))
        })
        .map(|(project_path, board, initial)| {
            let editor = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("xdc")
                    .searchable(false)
                    .line_number(true)
                    .folding(true)
                    .indent_guides(true)
                    .soft_wrap(false)
                    .tab_size(TabSize {
                        tab_size: 4,
                        hard_tabs: false,
                    })
                    .default_value(initial.clone())
            });
            editor.update(cx, |state, cx| {
                state.set_highlighter_factory(highlighter_factory(), cx);
                state.set_highlighter("xdc", cx);
            });
            let subscription = cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.error = None;
                    cx.notify();
                }
            });
            let smooth_scroll = SmoothEditorScroll::new(&editor);
            ProjectBitstreamState {
                project_path,
                board,
                initial,
                editor,
                smooth_scroll,
                _subscription: subscription,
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
            host,
            main_window,
            focus_handle: cx.focus_handle(),
            nav_scroll: SmoothScrollHandle::default(),
            content_scroll: SmoothScrollHandle::default(),
            base_settings: settings.clone(),
            selected_section: SettingsSection::Theme,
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
            sv_indent_spaces: settings.sv_indent_spaces,
            theme: settings.theme,
            ui_scale,
            ui_scale_slider,
            ui_scale_input,
            editor_font_size,
            editor_font_size_slider,
            editor_font_size_input,
            syncing_numeric_inputs: false,
            _ui_scale_slider_subscription: ui_scale_slider_subscription,
            _ui_scale_input_subscription: ui_scale_input_subscription,
            _editor_font_size_slider_subscription: editor_font_size_slider_subscription,
            _editor_font_size_input_subscription: editor_font_size_input_subscription,
            keymap: settings.keymap,
            shortcuts: settings.shortcuts,
            recording_shortcut: None,
            recording_error: None,
            _shortcut_search_subscription: shortcut_search_subscription,
            _shortcut_keystroke_interceptor: shortcut_keystroke_interceptor,
            stale_build_behavior: settings.stale_build_behavior,
            failed_timing_load_behavior: settings.failed_timing_load_behavior,
            always_save_vivado_checkpoint: settings.always_save_vivado_checkpoint,
            build_timing_strategy: settings.build_timing_strategy,
            show_fps: settings.show_fps,
            send_analytics: settings.send_analytics,
            send_crash_reports: settings.send_crash_reports,
            project_bitstream,
            toolchain_manager,
            toolchain_snapshot,
            toolchain_busy: false,
            toolchain_progress: None,
            toolchain_message: None,
            toolchain_error: None,
            confirm_dialog: None,
            confirm_dialog_pending: false,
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
            self.base_settings.cu_open_source_build = false;
        }
        if self
            .toolchain_snapshot
            .au_pt_backend_disabled_reason()
            .is_some()
        {
            self.base_settings.au_pt_open_source_build = false;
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

    fn select_keymap_preset(&mut self, preset: KeymapPreset, cx: &mut Context<Self>) {
        if self.keymap == preset {
            return;
        }
        self.keymap = preset;
        self.shortcuts.clear();
        self.recording_shortcut = None;
        self.recording_error = None;
        self.error = None;
        cx.notify();
    }

    fn clear_shortcut(&mut self, spec: &'static ShortcutSpec, cx: &mut Context<Self>) {
        let os = cx.platform_info().os;
        set_shortcut_override(&mut self.shortcuts, spec, self.keymap, None, os);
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
                    set_shortcut_override(
                        &mut self.shortcuts,
                        spec,
                        self.keymap,
                        Some(canonical),
                        os,
                    );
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

    #[cfg(test)]
    pub(crate) fn bitstream_editor(&self) -> Option<Entity<EditorState>> {
        self.project_bitstream
            .as_ref()
            .map(|state| state.editor.clone())
    }

    fn confirm_modal_blocked(&self) -> bool {
        self.confirm_dialog.is_some() || self.confirm_dialog_pending
    }

    pub(super) fn confirm_remove_toolchain(
        &mut self,
        package: PackageId,
        id: String,
        version: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.toolchain_busy {
            return;
        }
        if let Some(confirm_dialog) = self.confirm_dialog {
            if confirm_dialog
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                return;
            }
            self.confirm_dialog = None;
        }
        if self.confirm_dialog_pending {
            return;
        }

        let package_name = match package {
            PackageId::OssCad => "OSS CAD Suite",
            PackageId::OpenXc7 => "openXC7",
            PackageId::Ty => "Ty",
            PackageId::Git => "Git",
        };
        let prompt = ConfirmationPrompt::new(
            format!(
                "Remove {package_name} {version}? You can download it again later from Settings."
            ),
            "Remove",
            "Cancel",
        )
        .destructive();
        let title = format!("Remove {package_name}?");

        self.confirm_dialog_pending = true;
        cx.notify();

        let settings_entity = cx.entity().downgrade();
        let settings_entity_on_close = settings_entity.clone();
        let settings_window = window.window_handle();
        cx.spawn_in(window, async move |this, cx| {
            let open_task = this.update_in(cx, |_, parent_window, cx| {
                open_alchitry_dialog(
                    AlchitryDialogOptions::new(title),
                    parent_window,
                    cx,
                    move |_window, cx| {
                        ConfirmationDialog::new(
                            prompt,
                            move |confirmed, cx| {
                                if confirmed {
                                    let _ = settings_entity.update(cx, |settings, cx| {
                                        settings.start_toolchain_action(
                                            ToolchainAction::Remove { package, id },
                                            cx,
                                        );
                                    });
                                }
                            },
                            cx,
                        )
                    },
                    move |handle, cx| {
                        let is_current = settings_entity_on_close
                            .update(cx, |settings, cx| {
                                let is_current =
                                    settings.confirm_dialog.is_some_and(|dialog_window| {
                                        dialog_window.window_id() == handle.window_id()
                                    });
                                if is_current {
                                    settings.confirm_dialog = None;
                                    settings.confirm_dialog_pending = false;
                                }
                                cx.notify();
                                is_current
                            })
                            .unwrap_or(false);
                        if is_current {
                            let _ =
                                settings_window.update(cx, |_, window, _| window.activate_window());
                        }
                    },
                )
            });
            let result = match open_task {
                Ok(open_task) => open_task.await,
                Err(error) => Err(error),
            };
            let _ = this.update_in(cx, |settings, window, cx| {
                settings.confirm_dialog_pending = false;
                match result {
                    Ok((handle, _)) => {
                        settings.confirm_dialog = Some(handle);
                        window.blur(cx);
                    }
                    Err(error) => {
                        settings.toolchain_error =
                            Some(format!("Could not open confirmation dialog: {error}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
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
                if let SettingsHost::Labs(shell) = &self.host {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.refresh_git_status(cx);
                    });
                }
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

    pub(super) fn set_ui_scale_percent(
        &mut self,
        percent: f32,
        sync_slider: bool,
        sync_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clamped_percent = percent.clamp(MIN_UI_SCALE * 100.0, MAX_UI_SCALE * 100.0);
        self.ui_scale = clamped_percent / 100.0;
        if sync_slider {
            self.ui_scale_slider.update(cx, |slider, cx| {
                slider.set_value(clamped_percent, window, cx)
            });
        }
        if sync_input {
            let formatted = format_ui_scale_percent(self.ui_scale);
            if self.ui_scale_input.read(cx).value().as_ref() != formatted {
                self.syncing_numeric_inputs = true;
                self.ui_scale_input
                    .update(cx, |input, cx| input.set_value(formatted, window, cx));
                self.syncing_numeric_inputs = false;
            }
        }
        self.error = None;
        cx.notify();
    }

    pub(super) fn reset_ui_scale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_ui_scale_percent(DEFAULT_UI_SCALE * 100.0, true, true, window, cx);
    }

    pub(super) fn set_editor_font_size(
        &mut self,
        size: f32,
        sync_slider: bool,
        sync_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clamped = clamp_editor_font_size(size);
        self.editor_font_size = clamped;
        if sync_slider {
            self.editor_font_size_slider
                .update(cx, |slider, cx| slider.set_value(clamped, window, cx));
        }
        if sync_input {
            let formatted = format_editor_font_size(clamped);
            if self.editor_font_size_input.read(cx).value().as_ref() != formatted {
                self.syncing_numeric_inputs = true;
                self.editor_font_size_input
                    .update(cx, |input, cx| input.set_value(formatted, window, cx));
                self.syncing_numeric_inputs = false;
            }
        }
        self.error = None;
        cx.notify();
    }

    pub(super) fn reset_editor_font_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_editor_font_size(DEFAULT_EDITOR_FONT_SIZE, true, true, window, cx);
    }

    pub(super) fn reset_project_bitstream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.project_bitstream.as_mut() else {
            return;
        };
        let default_xdc = default_board_bitstream_xdc(state.board);
        state
            .editor
            .update(cx, |editor, cx| editor.set_value(default_xdc, window, cx));
        self.error = None;
        cx.notify();
    }

    pub(super) fn current_project_bitstream(
        &self,
        cx: &App,
    ) -> Option<(PathBuf, Board, String, bool)> {
        let state = self.project_bitstream.as_ref()?;
        let xdc = state.editor.read(cx).value().replace("\r\n", "\n");
        let initial = state.initial.replace("\r\n", "\n");
        let changed = xdc != initial;
        Some((state.project_path.clone(), state.board, xdc, changed))
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording_shortcut = None;
        self.recording_error = None;
        let ui_scale = match self.ui_scale_input.read(cx).value().trim().parse::<f32>() {
            Ok(percent)
                if percent.is_finite()
                    && (MIN_UI_SCALE * 100.0..=MAX_UI_SCALE * 100.0).contains(&percent) =>
            {
                percent / 100.0
            }
            _ => {
                self.error = Some(format!(
                    "UI scale must be a number between {}% and {}%.",
                    (MIN_UI_SCALE * 100.0).round() as u32,
                    (MAX_UI_SCALE * 100.0).round() as u32,
                ));
                cx.notify();
                return;
            }
        };
        let editor_font_size = match self
            .editor_font_size_input
            .read(cx)
            .value()
            .trim()
            .parse::<f32>()
        {
            Ok(size)
                if size.is_finite()
                    && (MIN_EDITOR_FONT_SIZE..=MAX_EDITOR_FONT_SIZE).contains(&size) =>
            {
                size
            }
            _ => {
                self.error = Some(format!(
                    "Editor text size must be a number between {} px and {} px.",
                    MIN_EDITOR_FONT_SIZE.round() as u32,
                    MAX_EDITOR_FONT_SIZE.round() as u32,
                ));
                cx.notify();
                return;
            }
        };
        let bitstream_update = match self.current_project_bitstream(cx) {
            Some((path, board, xdc, true)) => Some((path, board, xdc)),
            _ => None,
        };
        let updated = ToolSettings {
            vivado_path: clean_input_path(&self.vivado_path_input.read(cx).value()),
            icecube_path: clean_input_path(&self.icecube_path_input.read(cx).value()),
            icecube_license: clean_input_path(&self.icecube_license_input.read(cx).value()),
            user_library_path: clean_input_path(&self.user_library_path_input.read(cx).value()),
            stale_build_behavior: self.stale_build_behavior,
            failed_timing_load_behavior: self.failed_timing_load_behavior,
            always_save_vivado_checkpoint: self.always_save_vivado_checkpoint,
            build_timing_strategy: self.build_timing_strategy,
            editor_line_wrap: self.editor_line_wrap,
            build_log_line_wrap: self.build_log_line_wrap,
            editor_scrollbar: self.editor_scrollbar,
            build_log_scrollbar: self.build_log_scrollbar,
            sv_indent_spaces: self.sv_indent_spaces,
            theme: self.theme,
            ui_scale,
            editor_font_size,
            keymap: self.keymap,
            shortcuts: self.shortcuts.clone(),
            show_fps: self.show_fps,
            send_analytics: self.send_analytics,
            send_crash_reports: self.send_crash_reports,
            ..self.base_settings.clone()
        };
        let host = self.host.clone();
        match self
            .main_window
            .update(cx, |_, main_window, cx| match host {
                SettingsHost::Labs(shell) => shell.update(cx, |shell, cx| {
                    if let Some((path, board, xdc)) = bitstream_update {
                        shell.apply_project_bitstream_xdc(&path, board, xdc, main_window, cx)?;
                    }
                    shell.apply_settings(updated, main_window, cx)
                }),
                SettingsHost::Loader(loader) => loader.update(cx, |loader, cx| {
                    loader.apply_settings(updated, main_window, cx)
                }),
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
            SettingsSection::StaleBuild => "settings-section-stale-build",
            SettingsSection::Timing => "settings-section-timing",
            SettingsSection::Bitstream => "settings-section-bitstream",
            SettingsSection::UserLibrary => "settings-section-user-library",
            SettingsSection::LineWrap => "settings-section-line-wrap",
            SettingsSection::Formatting => "settings-section-formatting",
            SettingsSection::Scrollbars => "settings-section-scrollbars",
            SettingsSection::EditorTextSize => "settings-section-editor-text-size",
            SettingsSection::Theme => "settings-section-theme",
            SettingsSection::UiScale => "settings-section-ui-scale",
            SettingsSection::UiOptions => "settings-section-ui-options",
            SettingsSection::Shortcuts => "settings-section-shortcuts",
            SettingsSection::Telemetry => "settings-section-telemetry",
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

    fn render_settings_tree(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tree = TreeView::new(
            "settings-tree",
            vec![
                self.render_tree_group(
                    SettingsGroup::Appearance,
                    "Appearance",
                    vec![
                        self.section_tree_item(SettingsSection::Theme, "Theme"),
                        self.section_tree_item(SettingsSection::UiScale, "UI Scale"),
                        self.section_tree_item(SettingsSection::Scrollbars, "Scroll Bars"),
                        self.section_tree_item(SettingsSection::UiOptions, "UI Options"),
                    ],
                ),
                self.render_tree_group(
                    SettingsGroup::Editor,
                    "Editor",
                    vec![
                        self.section_tree_item(SettingsSection::EditorTextSize, "Text Size"),
                        self.section_tree_item(SettingsSection::LineWrap, "Line Wrapping"),
                        self.section_tree_item(SettingsSection::Formatting, "Formatting"),
                        self.section_tree_item(SettingsSection::Shortcuts, "Shortcuts"),
                    ],
                ),
                self.render_tree_group(
                    SettingsGroup::Toolchains,
                    "Toolchains",
                    vec![
                        self.section_tree_item(SettingsSection::OpenSource, "External Tools"),
                        self.section_tree_item(SettingsSection::Vivado, "Vivado"),
                        self.section_tree_item(SettingsSection::IceCube, "iCEcube2"),
                    ],
                ),
                self.render_tree_group(
                    SettingsGroup::BuildAndLibrary,
                    "Build & Library",
                    vec![
                        self.section_tree_item(SettingsSection::StaleBuild, "Stale Bin Files"),
                        self.section_tree_item(SettingsSection::Timing, "Timing & Closure"),
                        self.section_tree_item(SettingsSection::UserLibrary, "User Library"),
                    ],
                ),
                self.render_tree_group(
                    SettingsGroup::Project,
                    "Project",
                    vec![self.section_tree_item(SettingsSection::Bitstream, "Vivado Bitstream")],
                ),
                self.render_tree_group(
                    SettingsGroup::Privacy,
                    "Privacy",
                    vec![self.section_tree_item(SettingsSection::Telemetry, "Analytics & Crashes")],
                ),
            ],
            Self::tree_state_mut,
        )
        .indent_step(14.0)
        .render(&self.tree_state, window, cx);
        div().p_2().text_sm().child(tree)
    }

    pub(crate) fn section_title(&self) -> &'static str {
        match self.selected_section {
            SettingsSection::Theme => "Theme",
            SettingsSection::UiScale => "UI Scale",
            SettingsSection::Scrollbars => "Scroll Bars",
            SettingsSection::UiOptions => "UI Options",
            SettingsSection::EditorTextSize => "Text Size",
            SettingsSection::LineWrap => "Line Wrapping",
            SettingsSection::Formatting => "Formatting",
            SettingsSection::Shortcuts => "Shortcuts",
            SettingsSection::OpenSource => "External Tools",
            SettingsSection::Vivado => "Vivado",
            SettingsSection::IceCube => "iCEcube2",
            SettingsSection::StaleBuild => "Rebuild Stale Bin Files",
            SettingsSection::Timing => "Timing & Closure",
            SettingsSection::UserLibrary => "User Library",
            SettingsSection::Bitstream => "Vivado Bitstream",
            SettingsSection::Telemetry => "Analytics & Crash Reporting",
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
        let confirm_modal_blocked = self.confirm_modal_blocked();
        div()
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        smooth_vertical_scroll_region(
                            "settings-navigation",
                            "settings-navigation-scroll",
                            &self.nav_scroll,
                            self.render_settings_tree(window, cx),
                        )
                        .w(rems(13.5))
                        .flex_shrink_0()
                        .border_r_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().tab_active),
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
                                    self.render_settings_form(window, cx),
                                )
                                .flex_1()
                                .min_h_0()
                                .test_support(),
                            )
                            .child(
                                dialog_footer(cx)
                                    .child(
                                        secondary_button("cancel-settings", "Cancel", cx).on_click(
                                            cx.listener(|_, _, window, _| {
                                                window.remove_window();
                                            }),
                                        ),
                                    )
                                    .child(primary_button("save-settings", "Save", cx).on_click(
                                        cx.listener(|this, _, window, cx| this.save(window, cx)),
                                    )),
                            ),
                    ),
            )
            .when(confirm_modal_blocked, |this| {
                this.child(modal_backdrop(
                    Corners::all(px(0.)),
                    cx,
                    cx.listener(|this, _, _, cx| {
                        if let Some(confirm_dialog) = this.confirm_dialog {
                            let _ =
                                confirm_dialog.update(cx, |_, window, _| window.activate_window());
                        }
                    }),
                ))
            })
    }
}

fn format_ui_scale_percent(scale: f32) -> String {
    format!("{}", (scale * 100.0).round() as u32)
}

fn format_editor_font_size(size: f32) -> String {
    if (size - size.round()).abs() < 0.05 {
        format!("{}", size.round() as u32)
    } else {
        format!("{size:.1}")
    }
}
