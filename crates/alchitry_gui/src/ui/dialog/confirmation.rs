use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    base::TestSupportExt,
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
    },
    prelude::FluentBuilder as _,
    *,
};

use super::dialog_footer;

type DismissableConfirmationChoice = Box<dyn FnOnce(Option<bool>, &mut App) + 'static>;

pub(crate) struct ConfirmationPrompt {
    message: String,
    confirm_label: String,
    cancel_label: Option<String>,
    destructive: bool,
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
            cancel_label: Some(cancel_label.into()),
            destructive: false,
            dismiss_result: false,
        }
    }

    pub(crate) fn info(message: impl Into<String>, ok_label: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            confirm_label: ok_label.into(),
            cancel_label: None,
            destructive: false,
        }
    }

    pub(crate) fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }
}

pub(crate) struct ConfirmationDialog {
    message: String,
    confirm_label: String,
    cancel_label: Option<String>,
    destructive: bool,
    on_choice: Rc<RefCell<Option<DismissableConfirmationChoice>>>,
}

impl ConfirmationDialog {
    pub(crate) fn new(
        prompt: ConfirmationPrompt,
        on_choice: impl FnOnce(bool, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_dismissable(
            prompt,
            move |choice, cx| on_choice(choice.unwrap_or(false), cx),
            cx,
        )
    }

    pub(crate) fn new_dismissable(
        prompt: ConfirmationPrompt,
        on_choice: impl FnOnce(Option<bool>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let on_choice = Rc::new(RefCell::new(Some(
            Box::new(on_choice) as DismissableConfirmationChoice
        )));
        let release_choice = on_choice.clone();
        cx.on_release(move |_, cx| {
            cx.defer(move |cx| {
                let Some(on_choice) = release_choice.borrow_mut().take() else {
                    return;
                };
                on_choice(None, cx);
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
            cx.defer(move |cx| on_choice(Some(confirmed), cx));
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
                    .id("confirmation-message")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .max_w(px(440.))
                    .p_6()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.message.clone()),
            )
            .child(
                dialog_footer(cx)
                    .when_some(self.cancel_label.clone(), |footer, cancel_label| {
                        footer.child(
                            Button::new("confirmation-cancel")
                                .outline()
                                .label(cancel_label)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.choose(false, window, cx)
                                })),
                        )
                    })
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialogChoice {
    Primary,
    Secondary,
    Cancel,
}

type ChoiceCallback = Box<dyn FnOnce(DialogChoice, &mut App) + 'static>;

pub(crate) struct ChoicePrompt {
    message: String,
    primary_label: String,
    secondary_label: String,
    cancel_label: String,
    secondary_destructive: bool,
}

impl ChoicePrompt {
    pub(crate) fn new(
        message: impl Into<String>,
        primary_label: impl Into<String>,
        secondary_label: impl Into<String>,
        cancel_label: impl Into<String>,
    ) -> Self {
        Self {
            message: message.into(),
            primary_label: primary_label.into(),
            secondary_label: secondary_label.into(),
            cancel_label: cancel_label.into(),
            secondary_destructive: false,
        }
    }

    pub(crate) fn secondary_destructive(mut self) -> Self {
        self.secondary_destructive = true;
        self
    }
}

pub(crate) struct ChoiceDialog {
    message: String,
    primary_label: String,
    secondary_label: String,
    cancel_label: String,
    secondary_destructive: bool,
    on_choice: Rc<RefCell<Option<ChoiceCallback>>>,
}

impl ChoiceDialog {
    pub(crate) fn new(
        prompt: ChoicePrompt,
        on_choice: impl FnOnce(DialogChoice, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let on_choice = Rc::new(RefCell::new(Some(Box::new(on_choice) as ChoiceCallback)));
        let release_choice = on_choice.clone();
        cx.on_release(move |_, cx| {
            cx.defer(move |cx| {
                let Some(on_choice) = release_choice.borrow_mut().take() else {
                    return;
                };
                on_choice(DialogChoice::Cancel, cx);
            });
        })
        .detach();

        Self {
            message: prompt.message,
            primary_label: prompt.primary_label,
            secondary_label: prompt.secondary_label,
            cancel_label: prompt.cancel_label,
            secondary_destructive: prompt.secondary_destructive,
            on_choice,
        }
    }

    fn choose(&mut self, choice: DialogChoice, window: &mut Window, cx: &mut Context<Self>) {
        window.remove_window();
        if let Some(on_choice) = self.on_choice.borrow_mut().take() {
            cx.defer(move |cx| on_choice(choice, cx));
        }
    }
}

impl Render for ChoiceDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .min_w(px(560.))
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
                        Button::new("choice-cancel")
                            .ghost()
                            .label(self.cancel_label.clone())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose(DialogChoice::Cancel, window, cx)
                            })),
                    )
                    .child({
                        let button = Button::new("choice-secondary")
                            .label(self.secondary_label.clone())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose(DialogChoice::Secondary, window, cx)
                            }));
                        if self.secondary_destructive {
                            button.danger()
                        } else {
                            button.outline()
                        }
                    })
                    .child(
                        Button::new("choice-primary")
                            .primary()
                            .label(self.primary_label.clone())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose(DialogChoice::Primary, window, cx)
                            })),
                    ),
            )
    }
}
