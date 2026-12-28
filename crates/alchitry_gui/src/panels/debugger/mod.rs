//! Hardware Debugger dock panel for configuring probes, triggers, live RAM
//! depth reclamation, and streaming captures on connected Alchitry boards.

pub(crate) mod state;

use gpui_kit::{
    base::{Disableable as _, StyledExt as _},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        dock::{BasePanel, Panel, PanelEvent},
    },
    prelude::FluentBuilder as _,
    *,
};

use alchitry_interface::debugger::TriggerRule;
pub(crate) use state::HardwareDebuggerState;

pub(crate) struct HardwareDebuggerPanel {
    pub(crate) state: HardwareDebuggerState,
    focus_handle: FocusHandle,
}

impl EventEmitter<PanelEvent> for HardwareDebuggerPanel {}

impl Focusable for HardwareDebuggerPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for HardwareDebuggerPanel {
    fn panel_name(&self) -> &'static str {
        "HardwareDebuggerPanel"
    }

    fn closable(&self, _cx: &App) -> bool {
        true
    }

    fn zoomable(&self, _cx: &App) -> bool {
        false
    }
}

impl Panel for HardwareDebuggerPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        "Hardware Debugger"
    }

    fn toolbar_buttons(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Vec<Button>> {
        None
    }
}

impl HardwareDebuggerPanel {
    #[allow(dead_code)]
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            state: HardwareDebuggerState::default(),
            focus_handle: cx.focus_handle(),
        }
    }
}

fn trigger_rule_badge(rule: TriggerRule) -> &'static str {
    match rule {
        TriggerRule::DontCare => "X",
        TriggerRule::Low => "0",
        TriggerRule::High => "1",
        TriggerRule::Rising => "Rise",
        TriggerRule::Falling => "Fall",
        TriggerRule::AnyEdge => "Any",
    }
}

impl Render for HardwareDebuggerPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let depth = self.state.effective_uncompressed_depth();
        let active_bits = self.state.enabled_bit_count();
        let masking_enabled = self.state.supports_signal_masking();
        let supports_rle = self.state.supports_rle();
        let supports_stream = self.state.supports_streaming();

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(IconName::Cpu).small())
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .child("In-Chip Hardware Debugger"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(self.state.status_message.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "Active: {active_bits}b | Depth: {depth} samples | Pre-trigger: {}%",
                                self.state.pre_trigger_percent
                            )),
                    )
                    .when(supports_rle, |el| {
                        let rle_on = self.state.rle_enabled;
                        el.child(
                            Button::new("dbg-toggle-rle")
                                .xsmall()
                                .outline()
                                .label(if rle_on { "RLE: On" } else { "RLE: Off" })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.rle_enabled = !this.state.rle_enabled;
                                    cx.notify();
                                })),
                        )
                    })
                    .when(supports_stream, |el| {
                        let stream_on = self.state.streaming_mode;
                        el.child(
                            Button::new("dbg-toggle-stream")
                                .xsmall()
                                .outline()
                                .label(if stream_on {
                                    "Mode: Stream"
                                } else {
                                    "Mode: Trigger"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.streaming_mode = !this.state.streaming_mode;
                                    cx.notify();
                                })),
                        )
                    }),
            );

        let mut rows_list = div().flex().flex_col().gap_1().p_2().flex_1();
        if self.state.rows.is_empty() {
            rows_list = rows_list.child(
                div()
                    .p_4()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(
                        "No signals attached. Enable hardware debugging in project config, build, and connect over JTAG (USER4) or UART.",
                    ),
            );
        } else {
            for (idx, row) in self.state.rows.iter().enumerate() {
                let en_label = if row.enabled { "[x]" } else { "[ ]" };
                let trig_label = trigger_rule_badge(row.trigger_rule);
                rows_list = rows_list.child(
                    div()
                        .id(("dbg-row", idx))
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new(("dbg-en", idx))
                                        .xsmall()
                                        .ghost()
                                        .disabled(!masking_enabled)
                                        .label(en_label)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.toggle_signal_enabled(idx);
                                            cx.notify();
                                        })),
                                )
                                .child(div().text_sm().child(row.lucid_path.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("[{}b]", row.width)),
                                ),
                        )
                        .child(
                            Button::new(("dbg-trig", idx))
                                .xsmall()
                                .outline()
                                .label(format!("Trig: {trig_label}"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.state.cycle_trigger_rule(idx);
                                    cx.notify();
                                })),
                        ),
                );
            }
        }

        div()
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(header)
            .child(rows_list)
    }
}
