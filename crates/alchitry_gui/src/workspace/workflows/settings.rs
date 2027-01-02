use std::path::Path;

use alchitry_boards::Board;
use alchitry_project::set_project_bitstream_xdc;
use gpui_kit::{Context, Render, Window, *};

use crate::services::settings::{LineWrapTarget, clean_path};
use crate::ui::{
    AlchitryDialogOptions, TelemetryConsentChoice, TelemetryConsentDialog, open_alchitry_dialog,
};

use crate::windows::{SettingsSection, SettingsWindow};

use crate::workspace::{WorkspaceShell, shortcuts::apply_keybindings};

impl WorkspaceShell {
    pub(in crate::workspace) fn open_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_at(SettingsSection::Theme, window, cx);
    }

    pub(crate) fn open_settings_at(
        &mut self,
        initial_section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog_shell = cx.entity().downgrade();
        let main_window = window.window_handle();
        let settings = self.settings_store.settings().clone();
        #[cfg(test)]
        let toolchain_stores = self.toolchain_stores_override.clone();
        self.open_dialog(
            AlchitryDialogOptions::new("Settings")
                .default_size(size(px(1000.), px(850.)))
                .min_size(size(px(480.), px(360.))),
            window,
            cx,
            move |window, cx| {
                #[cfg(test)]
                if let Some(stores) = toolchain_stores {
                    return SettingsWindow::new_with_toolchain(
                        dialog_shell,
                        main_window,
                        settings,
                        crate::services::toolchain::ToolchainManager::with_stores(stores),
                        window,
                        cx,
                    )
                    .with_initial_section(initial_section);
                }
                SettingsWindow::new(dialog_shell, main_window, settings, window, cx)
                    .with_initial_section(initial_section)
            },
        );
    }

    pub(crate) fn open_dialog<V: Render + 'static>(
        &mut self,
        options: AlchitryDialogOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
        build_content: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static,
    ) {
        if let Some(dialog_window) = self.dialog_window {
            if dialog_window
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                return;
            }
            self.dialog_window = None;
        }
        if self.dialog_window_pending {
            return;
        }

        self.dialog_window_pending = true;
        cx.notify();
        let error_message = format!("Could not open {}", options.title.to_lowercase());
        let shell_entity = cx.entity().downgrade();
        let main_window = window.window_handle();
        cx.spawn_in(window, async move |this, cx| {
            let open_task = this.update_in(cx, |_, parent_window, cx| {
                open_alchitry_dialog(
                    options,
                    parent_window,
                    cx,
                    build_content,
                    move |handle, cx| {
                        let is_current = shell_entity
                            .update(cx, |shell, cx| {
                                let is_current = shell.dialog_window.is_some_and(|dialog_window| {
                                    dialog_window.window_id() == handle.window_id()
                                });
                                if is_current {
                                    shell.dialog_window = None;
                                    shell.dialog_window_pending = false;
                                }
                                cx.notify();
                                is_current
                            })
                            .unwrap_or(false);
                        if is_current {
                            let _ = main_window.update(cx, |_, window, _| window.activate_window());
                        }
                    },
                )
            });
            let result = match open_task {
                Ok(open_task) => open_task.await,
                Err(error) => Err(error),
            };
            let _ = this.update_in(cx, |shell, window, cx| {
                shell.dialog_window_pending = false;
                match result {
                    Ok((handle, _)) => {
                        shell.dialog_window = Some(handle);
                        window.blur(cx);
                    }
                    Err(error) => {
                        *shell.shared.status.borrow_mut() = format!("{error_message}: {error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_line_wrap(
        &mut self,
        target: LineWrapTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let wrap = !self.settings_store.line_wrap(target);
        if let Err(error) = self.settings_store.set_line_wrap(target, wrap) {
            *self.shared.status.borrow_mut() = format!("Could not save line wrap setting: {error}");
        }
        self.apply_line_wrap(target, wrap, window, cx);
        self.notify_panels(cx);
        cx.notify();
    }

    pub(crate) fn apply_project_bitstream_xdc(
        &mut self,
        project_path: &Path,
        board: Board,
        xdc: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        set_project_bitstream_xdc(project_path, board, &xdc)
            .map_err(|error| format!("Could not save project bitstream XDC: {error}"))?;
        if self.shared.session.borrow().is_some() {
            self.refresh_project_preserving_overlays(window, cx, None);
        }
        Ok(())
    }

    pub(crate) fn apply_settings(
        &mut self,
        updated: crate::services::settings::ToolSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let editor_line_wrap = updated.editor_line_wrap;
        let build_log_line_wrap = updated.build_log_line_wrap;
        let editor_scrollbar = updated.editor_scrollbar;
        let build_log_scrollbar = updated.build_log_scrollbar;
        let sv_indent_spaces = updated.sv_indent_spaces;
        let keymap = updated.keymap;
        let shortcuts = updated.shortcuts.clone();
        let previous_user_library =
            clean_path(self.settings_store.settings().user_library_path.as_deref());
        let next_user_library = clean_path(updated.user_library_path.as_deref());
        let user_library_changed = previous_user_library != next_user_library;
        self.settings_store.update(updated)?;
        alchitry_analytics::set_analytics_enabled(
            self.settings_store
                .settings()
                .send_analytics
                .unwrap_or(false),
        );
        alchitry_analytics::set_crash_reporting_enabled(
            self.settings_store
                .settings()
                .send_crash_reports
                .unwrap_or(false),
        );
        self.track_labs_opened(window);
        apply_keybindings(keymap, &shortcuts, cx);
        crate::theme::LabsTheme::from_settings(self.settings_store.settings()).apply(cx);
        cx.refresh_windows();
        self.apply_line_wrap(LineWrapTarget::Editor, editor_line_wrap, window, cx);
        self.apply_line_wrap(LineWrapTarget::BuildLog, build_log_line_wrap, window, cx);
        self.shared.editor_scrollbar.set(editor_scrollbar);
        self.shared.build_log_scrollbar.set(build_log_scrollbar);
        self.shared.sv_indent_spaces.set(sv_indent_spaces);
        self.prune_closed_editor_panels(cx);
        for entry in &self.editor_panels {
            entry
                .panel
                .update(cx, |panel, cx| panel.sync_overview_ruler(cx));
        }
        if user_library_changed && self.shared.session.borrow().is_some() {
            self.refresh_project_preserving_overlays(window, cx, None);
        }
        *self.shared.status.borrow_mut() = "Saved settings.".to_owned();
        self.notify_panels(cx);
        cx.notify();
        Ok(())
    }

    pub(crate) fn open_telemetry_consent_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial_analytics = self.settings_store.settings().send_analytics;
        let initial_crash_reports = self.settings_store.settings().send_crash_reports;
        let shell = cx.entity().downgrade();
        let main_window = window.window_handle();
        self.open_dialog(
            AlchitryDialogOptions::new("Analytics & Crash Reporting"),
            window,
            cx,
            move |_window, cx| {
                TelemetryConsentDialog::new(
                    initial_analytics,
                    initial_crash_reports,
                    move |choice, cx| {
                        let Some(choice) = choice else {
                            return;
                        };
                        let _ = main_window.update(cx, |_, main_window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.apply_telemetry_consent(choice, main_window, cx);
                            });
                        });
                    },
                    cx,
                )
            },
        );
    }

    fn apply_telemetry_consent(
        &mut self,
        choice: TelemetryConsentChoice,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = self
            .settings_store
            .set_telemetry_preferences(choice.send_analytics, choice.send_crash_reports)
        {
            *self.shared.status.borrow_mut() = format!("Could not save privacy settings: {error}");
        }
        alchitry_analytics::set_analytics_enabled(choice.send_analytics);
        alchitry_analytics::set_crash_reporting_enabled(choice.send_crash_reports);
        self.track_labs_opened(window);
        cx.notify();
    }

    fn apply_line_wrap(
        &mut self,
        target: LineWrapTarget,
        wrap: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            LineWrapTarget::Editor => {
                self.shared.editor_line_wrap.set(wrap);
                self.prune_closed_editor_panels(cx);
                for entry in &self.editor_panels {
                    let editor = entry.panel.read(cx).editor.clone();
                    editor.update(cx, |state, cx| state.set_soft_wrap(wrap, window, cx));
                }
                for panel in &self.sv_preview_panels {
                    let editor = panel.read(cx).editor.clone();
                    editor.update(cx, |state, cx| state.set_soft_wrap(wrap, window, cx));
                }
            }
            LineWrapTarget::BuildLog => {
                self.shared.build_log_line_wrap.set(wrap);
                let editor = self.output_panel.read(cx).editor.clone();
                editor.update(cx, |state, cx| state.set_soft_wrap(wrap, window, cx));
            }
        }
    }
}
