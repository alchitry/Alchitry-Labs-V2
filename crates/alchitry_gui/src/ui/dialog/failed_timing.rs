use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    base::TestSupportExt,
    component::{
        ActiveTheme, Icon, IconName,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
    },
    *,
};

use super::dialog_footer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailedTimingChoice {
    LoadAnyway,
    InspectTiming,
    Cancel,
}

type FailedTimingCallback = Box<dyn FnOnce(FailedTimingChoice, bool, &mut App) + 'static>;

pub(crate) struct FailedTimingPrompt {
    message: String,
    details: Option<String>,
    remember_label: String,
    load_anyway_label: String,
    inspect_label: String,
    cancel_label: String,
}

impl FailedTimingPrompt {
    pub(crate) fn new(message: impl Into<String>, details: Option<String>) -> Self {
        Self {
            message: message.into(),
            details,
            remember_label: "Remember my choice".to_owned(),
            load_anyway_label: "Load Anyway".to_owned(),
            inspect_label: "Inspect Timing".to_owned(),
            cancel_label: "Cancel".to_owned(),
        }
    }
}

pub(crate) struct FailedTimingDialog {
    message: String,
    details: Option<String>,
    remember_label: String,
    load_anyway_label: String,
    inspect_label: String,
    cancel_label: String,
    remember: bool,
    on_choice: Rc<RefCell<Option<FailedTimingCallback>>>,
}

impl FailedTimingDialog {
    pub(crate) fn new(
        prompt: FailedTimingPrompt,
        on_choice: impl FnOnce(FailedTimingChoice, bool, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let on_choice = Rc::new(RefCell::new(Some(
            Box::new(on_choice) as FailedTimingCallback
        )));
        let release_choice = on_choice.clone();
        cx.on_release(move |_, cx| {
            cx.defer(move |cx| {
                let Some(on_choice) = release_choice.borrow_mut().take() else {
                    return;
                };
                on_choice(FailedTimingChoice::Cancel, false, cx);
            });
        })
        .detach();

        Self {
            message: prompt.message,
            details: prompt.details,
            remember_label: prompt.remember_label,
            load_anyway_label: prompt.load_anyway_label,
            inspect_label: prompt.inspect_label,
            cancel_label: prompt.cancel_label,
            remember: false,
            on_choice,
        }
    }

    fn choose(&mut self, choice: FailedTimingChoice, window: &mut Window, cx: &mut Context<Self>) {
        let remember = self.remember && choice != FailedTimingChoice::Cancel;
        window.remove_window();
        if let Some(on_choice) = self.on_choice.borrow_mut().take() {
            cx.defer(move |cx| on_choice(choice, remember, cx));
        }
    }
}

impl Render for FailedTimingDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .w_full()
            .min_w(px(500.))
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
                            .flex()
                            .items_start()
                            .gap_3()
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .size(rems(1.25))
                                    .text_color(theme.warning),
                            )
                            .child(
                                div()
                                    .id("failed-timing-message")
                                    .test_support()
                                    .max_w(px(420.))
                                    .text_sm()
                                    .text_color(theme.foreground)
                                    .child(self.message.clone()),
                            ),
                    )
                    .children(self.details.clone().map(|details| {
                        div()
                            .id("failed-timing-details")
                            .test_support()
                            .px_3()
                            .py_2()
                            .rounded_sm()
                            .border_1()
                            .border_color(theme.danger.alpha(0.45))
                            .bg(theme.danger.alpha(0.08))
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.danger)
                            .child(details)
                    }))
                    .child(
                        Checkbox::new("failed-timing-remember")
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
                        Button::new("failed-timing-cancel")
                            .ghost()
                            .label(self.cancel_label.clone())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose(FailedTimingChoice::Cancel, window, cx)
                            })),
                    )
                    .child(
                        Button::new("failed-timing-load-anyway")
                            .outline()
                            .label(self.load_anyway_label.clone())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose(FailedTimingChoice::LoadAnyway, window, cx)
                            })),
                    )
                    .child(
                        Button::new("failed-timing-inspect")
                            .primary()
                            .label(self.inspect_label.clone())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose(FailedTimingChoice::InspectTiming, window, cx)
                            })),
                    ),
            )
    }
}
