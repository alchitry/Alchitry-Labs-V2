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

use super::{SmoothScrollExt, shell::WorkspaceShell};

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
        self.rename_target_file?;
        Some(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .relative()
                .overflow_hidden()
                .child(
                    div()
                        .id("workspace-form-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .restrict_scroll_to_axis()
                        .child(self.render_rename_file_form(cx))
                        .smooth_scroll(&self.rename_scroll),
                )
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
}
