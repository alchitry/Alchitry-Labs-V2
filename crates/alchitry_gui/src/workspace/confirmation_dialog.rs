use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
    },
    *,
};

use super::shell::WorkspaceShell;

type ConfirmationChoice =
    Box<dyn FnOnce(&mut WorkspaceShell, bool, &mut Window, &mut Context<WorkspaceShell>) + 'static>;

pub(crate) struct ConfirmationPrompt {
    message: String,
    confirm_label: String,
    cancel_label: String,
}

impl ConfirmationPrompt {
    pub(crate) fn new(
        message: impl Into<String>,
        confirm_label: impl Into<String>,
        cancel_label: impl Into<String>,
    ) -> Self {
        Self {
            message: message.into(),
            confirm_label: confirm_label.into(),
            cancel_label: cancel_label.into(),
        }
    }
}

pub(crate) struct ConfirmationDialog {
    shell: WeakEntity<WorkspaceShell>,
    main_window: AnyWindowHandle,
    message: String,
    confirm_label: String,
    cancel_label: String,
    on_choice: Rc<RefCell<Option<ConfirmationChoice>>>,
}

impl ConfirmationDialog {
    pub(crate) fn new(
        shell: WeakEntity<WorkspaceShell>,
        main_window: AnyWindowHandle,
        prompt: ConfirmationPrompt,
        on_choice: impl FnOnce(&mut WorkspaceShell, bool, &mut Window, &mut Context<WorkspaceShell>)
        + 'static,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let on_choice = Rc::new(RefCell::new(
            Some(Box::new(on_choice) as ConfirmationChoice),
        ));
        let release_choice = on_choice.clone();
        let release_shell = shell.clone();
        let release_main_window = main_window;
        cx.on_release(move |_, cx| {
            cx.defer(move |cx| {
                let Some(on_choice) = release_choice.borrow_mut().take() else {
                    return;
                };
                let _ = release_main_window.update(cx, |_, window, cx| {
                    let _ = release_shell.update(cx, |shell, cx| {
                        on_choice(shell, false, window, cx);
                    });
                });
            });
        })
        .detach();

        Self {
            shell,
            main_window,
            message: prompt.message,
            confirm_label: prompt.confirm_label,
            cancel_label: prompt.cancel_label,
            on_choice,
        }
    }

    fn choose(&mut self, confirmed: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(on_choice) = self.on_choice.borrow_mut().take() {
            let shell = self.shell.clone();
            let _ = self.main_window.update(cx, |_, main_window, cx| {
                let _ = shell.update(cx, |shell, cx| {
                    on_choice(shell, confirmed, main_window, cx);
                });
            });
        }
        window.remove_window();
    }
}

impl Render for ConfirmationDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .min_w(px(400.))
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_6()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.message.clone()),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .px_6()
                    .py_3()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("confirmation-cancel")
                            .outline()
                            .label(self.cancel_label.clone())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.choose(false, window, cx)),
                            ),
                    )
                    .child(
                        Button::new("confirmation-confirm")
                            .primary()
                            .label(self.confirm_label.clone())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.choose(true, window, cx)),
                            ),
                    ),
            )
    }
}
