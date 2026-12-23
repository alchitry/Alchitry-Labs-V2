use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
    },
    *,
};

use super::dialog_footer;

type ConfirmationChoice = Box<dyn FnOnce(bool, &mut App) + 'static>;

pub(crate) struct ConfirmationPrompt {
    message: String,
    confirm_label: String,
    cancel_label: String,
    destructive: bool,
    dismiss_result: bool,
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
            destructive: false,
            dismiss_result: false,
        }
    }

    pub(crate) fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    pub(crate) fn dismiss_as_confirm(mut self) -> Self {
        self.dismiss_result = true;
        self
    }
}

pub(crate) struct ConfirmationDialog {
    message: String,
    confirm_label: String,
    cancel_label: String,
    destructive: bool,
    on_choice: Rc<RefCell<Option<ConfirmationChoice>>>,
}

impl ConfirmationDialog {
    pub(crate) fn new(
        prompt: ConfirmationPrompt,
        on_choice: impl FnOnce(bool, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let on_choice = Rc::new(RefCell::new(
            Some(Box::new(on_choice) as ConfirmationChoice),
        ));
        let release_choice = on_choice.clone();
        let dismiss_result = prompt.dismiss_result;
        cx.on_release(move |_, cx| {
            cx.defer(move |cx| {
                let Some(on_choice) = release_choice.borrow_mut().take() else {
                    return;
                };
                on_choice(dismiss_result, cx);
            });
        })
        .detach();

        Self {
            message: prompt.message,
            confirm_label: prompt.confirm_label,
            cancel_label: prompt.cancel_label,
            destructive: prompt.destructive,
            on_choice,
        }
    }

    fn choose(&mut self, confirmed: bool, window: &mut Window, cx: &mut Context<Self>) {
        window.remove_window();
        if let Some(on_choice) = self.on_choice.borrow_mut().take() {
            cx.defer(move |cx| on_choice(confirmed, cx));
        }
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
                dialog_footer(cx)
                    .child(
                        Button::new("confirmation-cancel")
                            .outline()
                            .label(self.cancel_label.clone())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.choose(false, window, cx)),
                            ),
                    )
                    .child({
                        let button = Button::new("confirmation-confirm")
                            .label(self.confirm_label.clone())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.choose(true, window, cx)),
                            );
                        if self.destructive {
                            button.danger()
                        } else {
                            button.primary()
                        }
                    }),
            )
    }
}
