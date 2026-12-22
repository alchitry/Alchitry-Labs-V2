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
pub(crate) struct TelemetryConsentChoice {
    pub(crate) send_analytics: bool,
    pub(crate) send_crash_reports: bool,
}

type TelemetryConsentCallback = Box<dyn FnOnce(Option<TelemetryConsentChoice>, &mut App) + 'static>;

pub(crate) struct TelemetryConsentDialog {
    send_analytics: bool,
    send_crash_reports: bool,
    on_choice: Rc<RefCell<Option<TelemetryConsentCallback>>>,
}

impl TelemetryConsentDialog {
    pub(crate) fn new(
        initial_analytics: Option<bool>,
        initial_crash_reports: Option<bool>,
        on_choice: impl FnOnce(Option<TelemetryConsentChoice>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let on_choice = Rc::new(RefCell::new(Some(
            Box::new(on_choice) as TelemetryConsentCallback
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
            send_analytics: initial_analytics.unwrap_or(true),
            send_crash_reports: initial_crash_reports.unwrap_or(true),
            on_choice,
        }
    }

    fn choose(
        &mut self,
        choice: Option<TelemetryConsentChoice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.remove_window();
        if let Some(on_choice) = self.on_choice.borrow_mut().take() {
            cx.defer(move |cx| on_choice(choice, cx));
        }
    }
}

impl Render for TelemetryConsentDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let allow_label = if self.send_analytics || self.send_crash_reports {
            "Allow Selected"
        } else {
            "Save Preferences"
        };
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
                            .id("telemetry-consent-message")
                            .test_support()
                            .max_w(px(452.))
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                "Help improve Alchitry Labs by sharing anonymous usage data and crash reports.",
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                Checkbox::new("telemetry-consent-analytics")
                                    .label("Anonymous usage analytics")
                                    .checked(self.send_analytics)
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.send_analytics = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .pl_6()
                                    .max_w(px(428.))
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(
                                        "Records high-level actions such as builds, board loads, and simulations. Data is held privately by Aptabase and is never shared or sold to third parties.",
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                Checkbox::new("telemetry-consent-crashes")
                                    .label("Crash reports")
                                    .checked(self.send_crash_reports)
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.send_crash_reports = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .pl_6()
                                    .max_w(px(428.))
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(
                                        "Automatically sends panic backtraces and error diagnostics to Sentry to help fix bugs.",
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .max_w(px(452.))
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("Your choices can be changed at any time in Settings."),
                    ),
            )
            .child(
                dialog_footer(cx)
                    .flex_shrink_0()
                    .child(
                        Button::new("telemetry-consent-deny")
                            .outline()
                            .label("Deny All")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose(
                                    Some(TelemetryConsentChoice {
                                        send_analytics: false,
                                        send_crash_reports: false,
                                    }),
                                    window,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new("telemetry-consent-allow")
                            .primary()
                            .label(allow_label)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let choice = TelemetryConsentChoice {
                                    send_analytics: this.send_analytics,
                                    send_crash_reports: this.send_crash_reports,
                                };
                                this.choose(Some(choice), window, cx)
                            })),
                    ),
            )
    }
}
