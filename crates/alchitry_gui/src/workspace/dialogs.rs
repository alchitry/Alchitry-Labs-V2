use alchitry_project::NewFileKind;
use gpui_kit::{
    base::StyledExt,
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        input::Input,
    },
    *,
};
use rfd::{AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};

use super::shell::WorkspaceShell;

impl WorkspaceShell {
    pub(super) fn with_unsaved_confirmation(
        &mut self,
        operation: String,
        allow_discard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        continuation: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if !self.shared.documents.borrow().has_unsaved_changes() {
            continuation(self, window, cx);
            return;
        }
        let Some((dialog_id, project_revision)) = self.begin_dialog() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = AsyncMessageDialog::new()
                .set_level(MessageLevel::Warning)
                .set_title("Unsaved changes")
                .set_description(format!("Save your changes before you {operation}?"))
                .set_buttons(MessageButtons::YesNoCancel)
                .show()
                .await;
            let _ = this.update_in(cx, |shell, window, cx| {
                if !shell.dialog_is_current(dialog_id, project_revision) {
                    return;
                }
                shell.finish_dialog(dialog_id);
                let proceed = match result {
                    MessageDialogResult::Yes => {
                        shell.save_all(cx);
                        !shell.shared.documents.borrow().has_unsaved_changes()
                    }
                    MessageDialogResult::No => allow_discard,
                    _ => false,
                };
                if proceed {
                    continuation(shell, window, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn begin_dialog(&mut self) -> Option<(u64, u64)> {
        if self.pending_dialog.is_some() {
            return None;
        }
        self.next_dialog_id = self.next_dialog_id.wrapping_add(1);
        let id = self.next_dialog_id;
        self.pending_dialog = Some(id);
        Some((id, self.project_revision))
    }

    pub(super) fn dialog_is_current(&self, id: u64, project_revision: u64) -> bool {
        self.pending_dialog == Some(id) && self.project_revision == project_revision
    }

    pub(super) fn finish_dialog(&mut self, id: u64) {
        if self.pending_dialog == Some(id) {
            self.pending_dialog = None;
        }
    }

    pub(super) fn render_active_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let content = if self.rename_target_file.is_some() {
            self.render_rename_file_form(cx).into_any_element()
        } else if self.new_file_kind.is_some() {
            self.render_new_file_form(cx).into_any_element()
        } else if self.show_create_project {
            self.render_create_form(cx).into_any_element()
        } else if self.show_settings {
            self.render_settings_form(cx).into_any_element()
        } else {
            return None;
        };
        Some(
            div()
                .id("workspace-form-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .child(content)
                .into_any_element(),
        )
    }

    fn render_rename_file_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current_name = self
            .rename_target_file
            .and_then(|file| {
                self.shared.documents.borrow().get(file).and_then(|doc| {
                    doc.path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_owned)
                })
            })
            .unwrap_or_default();
        let mut form = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_8()
            .max_w(px(560.))
            .child(div().text_xl().font_semibold().child("Rename project file"))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("Current file: {current_name}")),
            )
            .child(Input::new(&self.rename_input));
        if let Some(error) = &self.rename_error {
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
                    Button::new("submit-rename-file")
                        .primary()
                        .label("Rename")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.submit_rename_file(window, cx)),
                        ),
                )
                .child(
                    Button::new("cancel-rename-file")
                        .outline()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_rename_file(cx))),
                ),
        )
    }

    fn render_new_file_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(kind) = self.new_file_kind else {
            return div();
        };
        let (title, extension) = match kind {
            NewFileKind::Lucid => ("New Lucid source", ".luc"),
            NewFileKind::SystemVerilog => ("New SystemVerilog source", ".sv"),
            NewFileKind::Acf => ("New constraint file", ".acf"),
            NewFileKind::PythonTest => ("New Python testbench", ".py"),
        };
        let mut form = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_8()
            .max_w(px(560.))
            .child(div().text_xl().font_semibold().child(title))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "The file will be created in its project folder with {extension}."
                    )),
            )
            .child(Input::new(&self.new_file_name_input));
        if let Some(error) = &self.new_file_error {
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
                    Button::new("create-project-file")
                        .primary()
                        .label("Create")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.submit_new_file(window, cx)),
                        ),
                )
                .child(
                    Button::new("cancel-create-file")
                        .outline()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_new_file(cx))),
                ),
        )
    }

    fn render_create_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let template = self.templates.get(self.selected_template);
        let template_name = template
            .map(|template| template.name.clone())
            .unwrap_or_default();
        let template_description = template
            .map(|template| template.description.clone())
            .unwrap_or_default();
        let board = template
            .and_then(|template| template.compatible_boards.get(self.selected_board))
            .map(|board| board.name().to_owned())
            .unwrap_or_else(|| "No compatible boards".to_owned());
        let destination = self
            .destination_parent
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "Choose a destination folder".to_owned());

        div()
            .flex()
            .flex_col()
            .gap_4()
            .p_8()
            .max_w(px(720.))
            .child(div().text_xl().font_semibold().child("Create a project"))
            .child(div().text_sm().child("Template"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("previous-template")
                            .outline()
                            .label("‹")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.select_template(-1, window, cx)
                            })),
                    )
                    .child(div().flex_1().child(template_name))
                    .child(Button::new("next-template").outline().label("›").on_click(
                        cx.listener(|this, _, window, cx| this.select_template(1, window, cx)),
                    )),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(template_description),
            )
            .child(div().text_sm().child("Project name"))
            .child(Input::new(&self.name_input))
            .child(div().text_sm().child("Compatible board"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("previous-board")
                            .outline()
                            .label("‹")
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_board(-1, cx))),
                    )
                    .child(div().flex_1().child(board))
                    .child(
                        Button::new("next-board")
                            .outline()
                            .label("›")
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_board(1, cx))),
                    ),
            )
            .child(div().text_sm().child("Destination"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("choose-destination")
                            .outline()
                            .label("Choose folder…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose_destination(window, cx)
                            })),
                    )
                    .child(div().flex_1().text_sm().child(destination)),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("create-project")
                            .primary()
                            .label("Create")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.create_selected_project(window, cx)
                            })),
                    )
                    .child(
                        Button::new("cancel-create")
                            .outline()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_create_project = false;
                                cx.notify();
                            })),
                    ),
            )
    }
}
