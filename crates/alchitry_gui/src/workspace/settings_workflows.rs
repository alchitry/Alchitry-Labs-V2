use std::path::Path;

use gpui_kit::{
    Context, Window,
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Sizable,
        button::{Button, ButtonVariants},
        input::{Input, InputState},
    },
    *,
};
use rfd::AsyncFileDialog;

use crate::settings::{
    LineWrapTarget, ToolSettings, clean_input_path, icecube_license_status, icecube_status,
    tclsh_status, vivado_status,
};

use super::shell::WorkspaceShell;

impl WorkspaceShell {
    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_create_project = false;
        self.new_file_kind = None;
        self.new_file_error = None;
        self.settings_error = None;

        let current = self.settings_store.settings().clone();
        let set_input = |input: &Entity<InputState>,
                         value: Option<&Path>,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            let text = value
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default();
            input.update(cx, |state, cx| state.set_value(text, window, cx));
        };
        set_input(
            &self.vivado_path_input,
            current.vivado_path.as_deref(),
            window,
            cx,
        );
        set_input(
            &self.icecube_path_input,
            current.icecube_path.as_deref(),
            window,
            cx,
        );
        set_input(
            &self.icecube_license_input,
            current.icecube_license.as_deref(),
            window,
            cx,
        );
        set_input(
            &self.tclsh_path_input,
            current.tclsh_path.as_deref(),
            window,
            cx,
        );

        self.show_settings = true;
        cx.notify();
    }

    pub(super) fn cancel_settings(&mut self, cx: &mut Context<Self>) {
        self.show_settings = false;
        self.settings_error = None;
        cx.notify();
    }

    pub(super) fn save_settings(&mut self, cx: &mut Context<Self>) {
        let updated = ToolSettings {
            vivado_path: clean_input_path(&self.vivado_path_input.read(cx).value()),
            icecube_path: clean_input_path(&self.icecube_path_input.read(cx).value()),
            icecube_license: clean_input_path(&self.icecube_license_input.read(cx).value()),
            tclsh_path: clean_input_path(&self.tclsh_path_input.read(cx).value()),
            ..self.settings_store.settings().clone()
        };
        match self.settings_store.update(updated) {
            Ok(()) => {
                self.show_settings = false;
                self.settings_error = None;
                *self.shared.status.borrow_mut() = "Saved toolchain settings.".to_owned();
                self.notify_panels(cx);
            }
            Err(error) => {
                self.settings_error = Some(error);
            }
        }
        cx.notify();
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
        self.notify_panels(cx);
        cx.notify();
    }

    pub(super) fn clear_settings_field(
        &mut self,
        input: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        input.update(cx, |state, cx| state.set_value("", window, cx));
        self.settings_error = None;
        cx.notify();
    }

    pub(super) fn browse_settings_folder(
        &mut self,
        title: &'static str,
        target: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((dialog_id, project_revision)) = self.begin_dialog() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let path = AsyncFileDialog::new()
                .set_title(title)
                .pick_folder()
                .await
                .map(|folder| folder.path().to_string_lossy().into_owned());
            let _ = this.update_in(cx, |shell, window, cx| {
                if !shell.dialog_is_current(dialog_id, project_revision) {
                    return;
                }
                shell.finish_dialog(dialog_id);
                if let Some(path) = path {
                    target.update(cx, |state, cx| state.set_value(path, window, cx));
                    shell.settings_error = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn browse_settings_file(
        &mut self,
        title: &'static str,
        filter: Option<(&'static str, &'static [&'static str])>,
        target: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((dialog_id, project_revision)) = self.begin_dialog() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let mut dialog = AsyncFileDialog::new().set_title(title);
            if let Some((label, extensions)) = filter {
                dialog = dialog.add_filter(label, extensions);
            }
            let path = dialog
                .pick_file()
                .await
                .map(|file| file.path().to_string_lossy().into_owned());
            let _ = this.update_in(cx, |shell, window, cx| {
                if !shell.dialog_is_current(dialog_id, project_revision) {
                    return;
                }
                shell.finish_dialog(dialog_id);
                if let Some(path) = path {
                    target.update(cx, |state, cx| state.set_value(path, window, cx));
                    shell.settings_error = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn render_settings_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let vivado_val = clean_input_path(&self.vivado_path_input.read(cx).value());
        let icecube_val = clean_input_path(&self.icecube_path_input.read(cx).value());
        let license_val = clean_input_path(&self.icecube_license_input.read(cx).value());
        let tclsh_val = clean_input_path(&self.tclsh_path_input.read(cx).value());

        let (vivado_ok, vivado_note) = vivado_status(vivado_val.as_deref());
        let (icecube_ok, icecube_note) = icecube_status(icecube_val.as_deref());
        let (license_ok, license_note) = icecube_license_status(license_val.as_deref());
        let (tclsh_ok, tclsh_note) = tclsh_status(tclsh_val.as_deref());

        let mut form = div()
            .id("settings-form")
            .test_support()
            .flex()
            .flex_col()
            .flex_1()
            .gap_4()
            .p_8()
            .max_w(px(760.))
            .child(div().text_xl().font_semibold().child("Toolchain Settings"))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Configure locations for vendor build tools. Leave a field blank to auto-detect standard installations or use PATH.",
                    ),
            )
            .child(self.render_path_setting_row(
                "Vivado location (Artix-7 boards: Au, Pt)",
                "settings-vivado-input",
                &self.vivado_path_input,
                "settings-vivado-browse",
                "settings-vivado-clear",
                vivado_ok,
                vivado_note,
                cx.listener(|this, _, window, cx| {
                    this.browse_settings_folder(
                        "Select Vivado Installation Folder",
                        this.vivado_path_input.clone(),
                        window,
                        cx,
                    )
                }),
                cx,
            ))
            .child(self.render_path_setting_row(
                "iCEcube2 location (iCE40 boards: Cu)",
                "settings-icecube-input",
                &self.icecube_path_input,
                "settings-icecube-browse",
                "settings-icecube-clear",
                icecube_ok,
                icecube_note,
                cx.listener(|this, _, window, cx| {
                    this.browse_settings_folder(
                        "Select iCEcube2 Installation Folder",
                        this.icecube_path_input.clone(),
                        window,
                        cx,
                    )
                }),
                cx,
            ))
            .child(self.render_path_setting_row(
                "iCEcube2 license file",
                "settings-icecube-license-input",
                &self.icecube_license_input,
                "settings-icecube-license-browse",
                "settings-icecube-license-clear",
                license_ok,
                license_note,
                cx.listener(|this, _, window, cx| {
                    this.browse_settings_file(
                        "Select iCEcube2 License File",
                        Some(("License File", &["dat"])),
                        this.icecube_license_input.clone(),
                        window,
                        cx,
                    )
                }),
                cx,
            ))
            .child(self.render_path_setting_row(
                "Tcl interpreter (for iCEcube2 backend)",
                "settings-tclsh-input",
                &self.tclsh_path_input,
                "settings-tclsh-browse",
                "settings-tclsh-clear",
                tclsh_ok,
                tclsh_note,
                cx.listener(|this, _, window, cx| {
                    this.browse_settings_file(
                        "Select Tcl Interpreter",
                        None,
                        this.tclsh_path_input.clone(),
                        window,
                        cx,
                    )
                }),
                cx,
            ));

        if let Some(error) = &self.settings_error {
            form = form.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }

        form.child(
            div()
                .flex()
                .gap_2()
                .child(
                    Button::new("save-settings")
                        .primary()
                        .label("Save")
                        .on_click(cx.listener(|this, _, _, cx| this.save_settings(cx))),
                )
                .child(
                    Button::new("cancel-settings")
                        .outline()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_settings(cx))),
                ),
        )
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
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_sm().font_medium().child(label))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(input_state).id(input_id)))
                    .child(
                        Button::new(browse_id)
                            .outline()
                            .small()
                            .label("Browse…")
                            .on_click(on_browse),
                    )
                    .child(
                        Button::new(clear_id)
                            .ghost()
                            .small()
                            .label("Clear")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.clear_settings_field(input_for_clear.clone(), window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(if status_ok {
                        cx.theme().muted_foreground
                    } else {
                        cx.theme().warning
                    })
                    .child(status_text),
            )
    }
}
