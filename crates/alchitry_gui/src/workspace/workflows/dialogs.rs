use gpui_kit::{
    base::StyledExt,
    component::{
        button::{Button, ButtonVariants},
        input::Input,
    },
    *,
};

use crate::ui::{
    AlchitryDialogOptions, ChoiceDialog, ChoicePrompt, ConfirmationDialog, ConfirmationPrompt,
    DialogChoice, FailedTimingChoice, FailedTimingDialog, FailedTimingPrompt, SmoothScrollExt,
    StaleBuildChoice, StaleBuildDialog, StaleBuildPrompt, form_error, section_description,
};

use crate::workspace::WorkspaceShell;

impl WorkspaceShell {
    pub(in crate::workspace) fn with_unsaved_confirmation(
        &mut self,
        operation: String,
        allow_discard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        continuation: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.save_all_documents(cx);
        if !self.shared.documents.borrow().has_unsaved_changes() {
            continuation(self, window, cx);
            return;
        }
        if !allow_discard {
            *self.shared.status.borrow_mut() =
                format!("Could not save changes before you {operation}; operation cancelled.");
            cx.notify();
            return;
        }
        let project_revision = self.project_revision;
        self.open_confirmation_dialog(
            "Could not save changes",
            ConfirmationPrompt::new(
                format!("Could not save your changes before you {operation}. Continue anyway?"),
                "Continue Anyway",
                "Cancel",
            ),
            window,
            cx,
            move |shell, confirmed, window, cx| {
                if shell.project_revision == project_revision && confirmed {
                    continuation(shell, window, cx);
                }
            },
        );
    }

    pub(in crate::workspace) fn open_confirmation_dialog(
        &mut self,
        title: impl Into<String>,
        prompt: ConfirmationPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_choice: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let title = title.into();
        let shell = cx.entity().downgrade();
        let main_window = window.window_handle();
        self.open_dialog(
            AlchitryDialogOptions::new(title),
            window,
            cx,
            move |_window, cx| {
                ConfirmationDialog::new(
                    prompt,
                    move |confirmed, cx| {
                        let _ = main_window.update(cx, |_, main_window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                on_choice(shell, confirmed, main_window, cx);
                            });
                        });
                    },
                    cx,
                )
            },
        );
    }

    pub(in crate::workspace) fn open_dismissable_confirmation_dialog(
        &mut self,
        title: impl Into<String>,
        prompt: ConfirmationPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_choice: impl FnOnce(&mut Self, Option<bool>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let title = title.into();
        let shell = cx.entity().downgrade();
        let main_window = window.window_handle();
        self.open_dialog(
            AlchitryDialogOptions::new(title),
            window,
            cx,
            move |_window, cx| {
                ConfirmationDialog::new_dismissable(
                    prompt,
                    move |choice, cx| {
                        let _ = main_window.update(cx, |_, main_window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                on_choice(shell, choice, main_window, cx);
                            });
                        });
                    },
                    cx,
                )
            },
        );
    }

    pub(in crate::workspace) fn open_choice_dialog(
        &mut self,
        title: impl Into<String>,
        prompt: ChoicePrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_choice: impl FnOnce(&mut Self, DialogChoice, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let title = title.into();
        let shell = cx.entity().downgrade();
        let main_window = window.window_handle();
        self.open_dialog(
            AlchitryDialogOptions::new(title).min_size(size(px(560.), px(200.))),
            window,
            cx,
            move |_window, cx| {
                ChoiceDialog::new(
                    prompt,
                    move |choice, cx| {
                        let _ = main_window.update(cx, |_, main_window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                on_choice(shell, choice, main_window, cx);
                            });
                        });
                    },
                    cx,
                )
            },
        );
    }

    pub(in crate::workspace) fn open_stale_build_dialog(
        &mut self,
        title: impl Into<String>,
        prompt: StaleBuildPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_choice: impl FnOnce(&mut Self, StaleBuildChoice, bool, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        let title = title.into();
        let shell = cx.entity().downgrade();
        let main_window = window.window_handle();
        self.open_dialog(
            AlchitryDialogOptions::new(title),
            window,
            cx,
            move |_window, cx| {
                StaleBuildDialog::new(
                    prompt,
                    move |choice, remember, cx| {
                        let _ = main_window.update(cx, |_, main_window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                on_choice(shell, choice, remember, main_window, cx);
                            });
                        });
                    },
                    cx,
                )
            },
        );
    }

    pub(in crate::workspace) fn open_failed_timing_dialog(
        &mut self,
        title: impl Into<String>,
        prompt: FailedTimingPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_choice: impl FnOnce(&mut Self, FailedTimingChoice, bool, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        let title = title.into();
        let shell = cx.entity().downgrade();
        let main_window = window.window_handle();
        self.open_dialog(
            AlchitryDialogOptions::new(title),
            window,
            cx,
            move |_window, cx| {
                FailedTimingDialog::new(
                    prompt,
                    move |choice, remember, cx| {
                        let _ = main_window.update(cx, |_, main_window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                on_choice(shell, choice, remember, main_window, cx);
                            });
                        });
                    },
                    cx,
                )
            },
        );
    }

    pub(in crate::workspace) fn begin_dialog(&mut self) -> Option<(u64, u64)> {
        if self.pending_dialog.is_some() {
            return None;
        }
        self.next_dialog_id = self.next_dialog_id.wrapping_add(1);
        let id = self.next_dialog_id;
        self.pending_dialog = Some(id);
        Some((id, self.project_revision))
    }

    pub(in crate::workspace) fn dialog_is_current(&self, id: u64, project_revision: u64) -> bool {
        self.pending_dialog == Some(id) && self.project_revision == project_revision
    }

    pub(in crate::workspace) fn finish_dialog(&mut self, id: u64) {
        if self.pending_dialog == Some(id) {
            self.pending_dialog = None;
        }
    }

    pub(in crate::workspace) fn render_active_dialog(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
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
            .child(section_description(
                format!("Current file: {current_name}"),
                cx,
            ))
            .child(Input::new(&self.rename_input));
        if let Some(error) = &self.rename_error {
            form = form.child(form_error(error.clone(), cx));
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
