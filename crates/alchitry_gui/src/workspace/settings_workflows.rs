use gpui_kit::{Context, Window, component::TitleBar, *};

use crate::settings::LineWrapTarget;

use super::{settings_window::SettingsWindow, shell::WorkspaceShell};

impl WorkspaceShell {
    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(settings_window) = self.settings_window {
            if settings_window
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                return;
            }
            self.settings_window = None;
        }
        if self.settings_window_pending {
            return;
        }

        self.settings_window_pending = true;
        cx.notify();
        let parent_bounds = window.bounds();
        let settings_size = size(
            parent_bounds.size.width.min(px(760.)),
            parent_bounds.size.height.min(px(520.)),
        );
        let mut options = TitleBar::window_options();
        options.kind = if cfg!(target_os = "linux") {
            WindowKind::Floating
        } else {
            WindowKind::Dialog
        };
        options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered_at(
            parent_bounds.center(),
            settings_size,
        )));
        options.window_min_size = Some(Size::new(px(480.), px(360.)));
        options.is_minimizable = false;

        let shell_entity = cx.entity().downgrade();
        let main_window = window.window_handle();
        let settings = self.settings_store.settings().clone();
        cx.spawn_in(window, async move |this, cx| {
            let open_task = this.update_in(cx, |_, _, cx| {
                let dialog_shell = shell_entity.clone();
                let dialog_main_window = main_window;
                let dialog_settings = settings.clone();
                gpui_kit::open_window(options, cx, move |window, cx| {
                    cx.new(|cx| {
                        SettingsWindow::new(
                            dialog_shell,
                            dialog_main_window,
                            dialog_settings,
                            window,
                            cx,
                        )
                    })
                })
            });
            let result = match open_task {
                Ok(open_task) => open_task.await.map(|(handle, _)| Some(handle)),
                Err(error) => Err(error),
            };
            let _ = this.update_in(cx, |shell, window, cx| {
                shell.settings_window_pending = false;
                match result {
                    Ok(Some(handle)) => {
                        shell.settings_window = Some(handle);
                        window.blur(cx);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        *shell.shared.status.borrow_mut() =
                            format!("Could not open settings: {error}");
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

    pub(super) fn apply_settings(
        &mut self,
        updated: crate::settings::ToolSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let editor_line_wrap = updated.editor_line_wrap;
        let build_log_line_wrap = updated.build_log_line_wrap;
        let editor_scrollbar = updated.editor_scrollbar;
        let build_log_scrollbar = updated.build_log_scrollbar;
        self.settings_store.update(updated)?;
        self.apply_line_wrap(LineWrapTarget::Editor, editor_line_wrap, window, cx);
        self.apply_line_wrap(LineWrapTarget::BuildLog, build_log_line_wrap, window, cx);
        self.shared.editor_scrollbar.set(editor_scrollbar);
        self.shared.build_log_scrollbar.set(build_log_scrollbar);
        self.prune_closed_editor_panels(cx);
        for entry in &self.editor_panels {
            entry
                .panel
                .update(cx, |panel, cx| panel.sync_overview_ruler(cx));
        }
        *self.shared.status.borrow_mut() = "Saved settings.".to_owned();
        self.notify_panels(cx);
        cx.notify();
        Ok(())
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
            }
            LineWrapTarget::BuildLog => {
                self.shared.build_log_line_wrap.set(wrap);
                let editor = self.output_panel.read(cx).editor.clone();
                editor.update(cx, |state, cx| state.set_soft_wrap(wrap, window, cx));
            }
        }
    }
}
