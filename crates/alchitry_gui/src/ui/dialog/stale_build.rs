use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    base::TestSupportExt,
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
    },
    *,
};

use super::dialog_footer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StaleBuildChoice {
    Rebuild,
    Skip,
    Cancel,
}

type StaleBuildCallback = Box<dyn FnOnce(StaleBuildChoice, bool, &mut App) + 'static>;

pub(crate) struct StaleBuildPrompt {
    message: String,
    remember_label: String,
    rebuild_label: String,
    skip_label: String,
    cancel_label: String,
}

impl StaleBuildPrompt {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            remember_label: "Remember my choice".to_owned(),
            rebuild_label: "Rebuild".to_owned(),
            skip_label: "Load Stale File".to_owned(),
            cancel_label: "Cancel".to_owned(),
        }
    }
}

pub(crate) struct StaleBuildDialog {
    message: String,
    remember_label: String,
    rebuild_label: String,
    skip_label: String,
    cancel_label: String,
    remember: bool,
    on_choice: Rc<RefCell<Option<StaleBuildCallback>>>,
}

impl StaleBuildDialog {
    pub(crate) fn new(
        prompt: StaleBuildPrompt,
        on_choice: impl FnOnce(StaleBuildChoice, bool, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let on_choice = Rc::new(RefCell::new(
            Some(Box::new(on_choice) as StaleBuildCallback),
        ));
        let release_choice = on_choice.clone();
        cx.on_release(move |_, cx| {
            cx.defer(move |cx| {
                let Some(on_choice) = release_choice.borrow_mut().take() else {
                    return;
                };
                on_choice(StaleBuildChoice::Cancel, false, cx);
            });
        })
        .detach();

        Self {
            message: prompt.message,
            remember_label: prompt.remember_label,
            rebuild_label: prompt.rebuild_label,
            skip_label: prompt.skip_label,
            cancel_label: prompt.cancel_label,
            remember: false,
            on_choice,
        }
    }

    fn choose(&mut self, choice: StaleBuildChoice, window: &mut Window, cx: &mut Context<Self>) {
        let remember = self.remember && choice != StaleBuildChoice::Cancel;
        window.remove_window();
        if let Some(on_choice) = self.on_choice.borrow_mut().take() {
            cx.defer(move |cx| on_choice(choice, remember, cx));
        }
    }
}

impl Render for StaleBuildDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w_full()
            .min_w(px(480.))
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .id("stale-build-message")
                            .test_support()
                            .max_w(px(432.))
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.message.clone()),
                    )
                    .child(
                        Checkbox::new("stale-build-remember")
                            .label(self.remember_label.clone())
                            .checked(self.remember)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.remember = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                dialog_footer(cx)
                    .flex_shrink_0()
                    .child(
                        Button::new("stale-build-cancel")
                            .ghost()
                            .label(self.cancel_label.clone())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose(StaleBuildChoice::Cancel, window, cx)
                            })),
                    )
                    .child(
                        Button::new("stale-build-skip")
                            .outline()
                            .label(self.skip_label.clone())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose(StaleBuildChoice::Skip, window, cx)
                            })),
                    )
                    .child(
                        Button::new("stale-build-rebuild")
                            .primary()
                            .label(self.rebuild_label.clone())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose(StaleBuildChoice::Rebuild, window, cx)
                            })),
                    ),
            )
    }
}
