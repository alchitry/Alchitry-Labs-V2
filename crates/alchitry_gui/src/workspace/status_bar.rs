use alchitry_boards::{BOARD_DISPLAY_ORDER, Board, FpgaFamily};
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme, IconName, Sizable,
        button::{Button, ButtonVariants},
        tooltip::Tooltip,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    load_status::{LoadOutcome, LoadUiState, StageStatus, format_bytes, format_duration},
    shell::WorkspaceShell,
};
use crate::jobs::{LoadFailureKind, LoadTarget};

/// A dull red that flags the frame time indicator when a frame was dropped.
const DROPPED_FRAME_COLOR: Hsla = hsla(0.0, 0.45, 0.45, 1.0);

fn family_label(family: FpgaFamily) -> &'static str {
    match family {
        FpgaFamily::Artix7 => "Artix-7",
        FpgaFamily::Ice40 => "iCE40",
    }
}

fn state_color(outcome: &LoadOutcome, has_warnings: bool, cx: &App) -> Hsla {
    let theme = cx.theme();
    match outcome {
        LoadOutcome::Running => theme.progress_bar,
        LoadOutcome::Succeeded { .. } if has_warnings => theme.warning,
        LoadOutcome::Succeeded { .. } => theme.success,
        LoadOutcome::Failed { .. } => theme.danger,
        LoadOutcome::Cancelled => theme.warning,
    }
}

fn fallback_anchor_bounds(window: &Window, right_offset: Pixels) -> Bounds<Pixels> {
    let viewport = window.viewport_size();
    Bounds::new(
        point(
            (viewport.width - right_offset).max(px(16.)),
            (viewport.height - px(28.)).max(px(16.)),
        ),
        size(px(1.), px(1.)),
    )
}

impl WorkspaceShell {
    pub(super) fn render_status_bar(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let fps = self.displayed_fps.label();
        let fps_tooltip = self.displayed_fps.tooltip();
        let fps_color = if self.displayed_fps.dropped {
            DROPPED_FRAME_COLOR
        } else {
            cx.theme().muted_foreground
        };
        let status_bar_border = cx.theme().status_bar_border;
        let status_bar_bg = cx.theme().status_bar;

        let load_pill = self
            .load_status
            .as_ref()
            .map(|load| self.render_load_pill(load, cx));
        let board_pill = self.render_board_pill(cx);

        let load_popover = self
            .load_status
            .as_ref()
            .filter(|load| load.popover_open)
            .map(|load| self.render_load_popover(load, window, cx));
        let board_popover = self
            .board_picker_open
            .then(|| self.render_board_picker_popover(window, cx));

        div()
            .id("workspace-status-bar")
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .h(rems(1.625))
            .px_3()
            .border_t_1()
            .border_color(status_bar_border)
            .bg(status_bar_bg)
            .text_xs()
            .test_support()
            // The status message (e.g. a build summary) can be long or even
            // multi-line; collapse it onto one line and clip it to the bar so
            // it can never wrap or paint out of the fixed-height status bar.
            .child(
                div()
                    .id("status-bar-message")
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(self.shared.status.borrow().replace(['\n', '\r'], " ")),
            )
            .children(load_pill)
            .children(board_pill)
            .child(
                div()
                    .id("frame-rate-indicator")
                    .test_support()
                    .flex_none()
                    .text_color(fps_color)
                    .aria_label(fps.clone())
                    .tooltip(move |window, cx| Tooltip::new(fps_tooltip.clone()).build(window, cx))
                    .child(fps),
            )
            .children(load_popover)
            .children(board_popover)
    }

    fn render_load_pill(
        &self,
        load: &LoadUiState,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let accent = state_color(&load.outcome, !load.warnings.is_empty(), cx);
        let label = load.pill_label();
        let bounds_cell = self.load_pill_bounds.clone();
        let hover_bg = theme.muted;

        let micro_progress = load.is_running().then(|| {
            let active = load.active_stage();
            let progress = active.and_then(|(_, stage)| stage.progress);
            let bar = div()
                .w(px(44.))
                .h(px(4.))
                .rounded_full()
                .bg(theme.border)
                .overflow_hidden()
                .relative()
                .child(if let Some((current, total)) = progress {
                    let frac = (current as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                    div().h_full().w(relative(frac)).bg(accent).rounded_full()
                } else {
                    // Sliding solid indicator across the micro-bar.
                    let offset = (load.animation_phase * 1.35) - 0.35;
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(offset))
                        .w(relative(0.35))
                        .bg(accent)
                        .rounded_full()
                });
            let metric = if let Some((current, total)) = progress {
                let pct = ((current as u128 * 100) / total.max(1) as u128).min(100);
                format!("{pct}%")
            } else if let Some((index, _)) = active {
                format!("{}/{}", index + 1, load.stages.len().max(1))
            } else {
                String::new()
            };
            (bar, metric)
        });

        let trailing_duration = matches!(load.outcome, LoadOutcome::Succeeded { .. })
            .then(|| format_duration(load.elapsed()));

        let aria = if let Some((_, metric)) = &micro_progress {
            format!("Board loader: {label} ({metric})")
        } else if let Some(dur) = &trailing_duration {
            format!("Board loader: {label} ({dur})")
        } else {
            format!("Board loader: {label}")
        };

        div()
            .id("status-bar-load-pill")
            .test_support()
            .aria_label(aria)
            .relative()
            .flex_none()
            .flex()
            .items_center()
            .gap_1p5()
            .h(rems(1.2))
            .px_2()
            .rounded_sm()
            .border_1()
            .border_color(accent.alpha(if load.popover_open { 0.95 } else { 0.6 }))
            .bg(if load.popover_open {
                theme.muted
            } else {
                theme.background
            })
            .text_color(if matches!(load.outcome, LoadOutcome::Failed { .. }) {
                theme.danger
            } else {
                theme.foreground
            })
            .cursor_pointer()
            .hover(move |pill| pill.bg(hover_bg))
            .tooltip(|window, cx| {
                Tooltip::new("Click to inspect board loader progress").build(window, cx)
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.board_picker_open = false;
                if let Some(load) = this.load_status.as_mut() {
                    load.popover_open = !load.popover_open;
                }
                cx.notify();
            }))
            .child(div().size(px(7.)).rounded_full().bg(accent).flex_none())
            .child(
                div()
                    .whitespace_nowrap()
                    .max_w(px(170.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(label),
            )
            .when_some(micro_progress, |pill, (bar, metric)| {
                pill.child(bar).when(!metric.is_empty(), |pill| {
                    pill.child(div().text_color(theme.muted_foreground).child(metric))
                })
            })
            .when_some(trailing_duration, |pill, dur| {
                pill.child(div().text_color(theme.muted_foreground).child(dur))
            })
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_cell.set(bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
    }

    fn render_load_popover(
        &self,
        load: &LoadUiState,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let accent = state_color(&load.outcome, !load.warnings.is_empty(), cx);
        let trigger = {
            let measured = self.load_pill_bounds.get();
            if measured.size.width > px(0.) {
                measured
            } else {
                fallback_anchor_bounds(window, px(140.))
            }
        };

        let mut meta_parts = Vec::new();
        if let Some(board) = load.board {
            meta_parts.push(board.name().to_owned());
        }
        if let Some(file_name) = &load.file_name {
            meta_parts.push(file_name.clone());
        }
        if load.is_running() || matches!(load.outcome, LoadOutcome::Succeeded { .. }) {
            meta_parts.push(format_duration(load.elapsed()));
        }
        let meta_line = meta_parts.join(" · ");

        let target = load.target;
        let show_details = load.show_details;
        let has_logs = !load.log_lines.is_empty();

        let body = if load.is_preflight_failure() {
            let (summary, detail) = match &load.outcome {
                LoadOutcome::Failed {
                    summary, detail, ..
                } => (summary.clone(), detail.clone()),
                _ => (String::new(), None),
            };
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_sm()
                .border_1()
                .border_color(theme.danger.alpha(0.55))
                .bg(theme.danger.alpha(0.1))
                .child(div().text_color(theme.danger).font_semibold().child(summary))
                .when_some(detail, |box_el, detail| {
                    box_el.child(div().text_color(theme.muted_foreground).child(detail))
                })
                .into_any_element()
        } else {
            let stage_rows = load.stages.iter().enumerate().map(|(index, stage)| {
                let (dot_color, text_color, semibold) = match stage.status {
                    StageStatus::Done => (theme.success, theme.muted_foreground, false),
                    StageStatus::Active => (theme.progress_bar, theme.foreground, true),
                    StageStatus::Failed => (theme.danger, theme.danger, true),
                    StageStatus::Pending => {
                        (theme.border, theme.muted_foreground.alpha(0.65), false)
                    }
                };
                let right_text = match stage.status {
                    StageStatus::Done => "Done".to_owned(),
                    StageStatus::Failed => "Failed".to_owned(),
                    StageStatus::Active => {
                        if let Some((current, total)) = stage.progress {
                            let pct = ((current as u128 * 100) / total.max(1) as u128).min(100);
                            format!("{pct}%")
                        } else {
                            stage.meta.clone().unwrap_or_else(|| "Working…".to_owned())
                        }
                    }
                    StageStatus::Pending => stage.meta.clone().unwrap_or_default(),
                };
                div()
                    .id(("load-stage-row", index))
                    .test_support()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_0p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(div().size(px(7.)).rounded_full().bg(dot_color).flex_none())
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(text_color)
                                    .when(semibold, |el| el.font_semibold())
                                    .child(stage.label.clone()),
                            ),
                    )
                    .when(!right_text.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_none()
                                .text_color(if stage.status == StageStatus::Failed {
                                    theme.danger
                                } else {
                                    theme.muted_foreground
                                })
                                .child(right_text),
                        )
                    })
            });

            let progress_block = match &load.outcome {
                LoadOutcome::Running => {
                    let active = load.active_stage();
                    let progress = active.and_then(|(_, stage)| stage.progress);
                    let caption_left = active
                        .map(|(index, stage)| {
                            format!(
                                "Step {} of {} · {}",
                                index + 1,
                                load.stages.len().max(1),
                                stage.label
                            )
                        })
                        .unwrap_or_else(|| "Working…".to_owned());
                    let caption_right = if let Some((current, total)) = progress {
                        let pct = ((current as u128 * 100) / total.max(1) as u128).min(100);
                        if total >= 1024 {
                            format!("{} / {} ({pct}%)", format_bytes(current), format_bytes(total))
                        } else {
                            format!("{pct}%")
                        }
                    } else {
                        "Working…".to_owned()
                    };
                    Some(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .mt_1()
                            .child(
                                div()
                                    .w_full()
                                    .h(px(6.))
                                    .rounded_full()
                                    .bg(theme.muted)
                                    .overflow_hidden()
                                    .relative()
                                    .child(if let Some((current, total)) = progress {
                                        let frac =
                                            (current as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                                        div()
                                            .h_full()
                                            .w(relative(frac))
                                            .bg(theme.progress_bar)
                                            .rounded_full()
                                    } else {
                                        let offset = (load.animation_phase * 1.35) - 0.35;
                                        div()
                                            .absolute()
                                            .top_0()
                                            .bottom_0()
                                            .left(relative(offset))
                                            .w(relative(0.35))
                                            .bg(theme.progress_bar)
                                            .rounded_full()
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .text_color(theme.muted_foreground)
                                    .child(caption_left)
                                    .child(caption_right),
                            ),
                    )
                }
                LoadOutcome::Succeeded { message } => Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .mt_1()
                        .child(
                            div()
                                .w_full()
                                .h(px(6.))
                                .rounded_full()
                                .bg(theme.muted)
                                .overflow_hidden()
                                .child(div().h_full().w_full().bg(accent).rounded_full()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_color(theme.muted_foreground)
                                .child(message.clone())
                                .child("100%"),
                        ),
                ),
                LoadOutcome::Failed {
                    summary, detail, ..
                } => Some(
                    div()
                        .mt_1()
                        .p_2()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.danger.alpha(0.55))
                        .bg(theme.danger.alpha(0.1))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_color(theme.danger)
                                .font_semibold()
                                .child(summary.clone()),
                        )
                        .when(show_details, |box_el| {
                            let mut lines = Vec::new();
                            if let Some(detail) = detail
                                && detail != summary
                            {
                                lines.push(detail.clone());
                            }
                            lines.extend(load.log_lines.iter().cloned());
                            if lines.is_empty() {
                                lines.push("No additional hardware output recorded.".to_owned());
                            }
                            box_el.child(
                                div()
                                    .pt_1()
                                    .border_t_1()
                                    .border_color(theme.border)
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.muted_foreground)
                                    .max_h(px(120.))
                                    .overflow_hidden()
                                    .child(lines.join("\n")),
                            )
                        }),
                ),
                LoadOutcome::Cancelled => Some(
                    div()
                        .mt_1()
                        .text_color(theme.warning)
                        .child("Board load was cancelled."),
                ),
            };

            let warnings_block = (!load.warnings.is_empty()).then(|| {
                div()
                    .mt_1()
                    .p_2()
                    .rounded_sm()
                    .border_1()
                    .border_color(theme.warning.alpha(0.55))
                    .bg(theme.warning.alpha(0.1))
                    .text_color(theme.warning)
                    .child(load.warnings.join("\n"))
            });

            let success_details = (matches!(load.outcome, LoadOutcome::Succeeded { .. })
                && show_details
                && has_logs)
                .then(|| {
                    div()
                        .mt_1()
                        .p_2()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.muted.alpha(0.5))
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .max_h(px(120.))
                        .overflow_hidden()
                        .child(load.log_lines.join("\n"))
                });

            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().flex().flex_col().gap_0p5().children(stage_rows))
                .children(progress_block)
                .children(warnings_block)
                .children(success_details)
                .into_any_element()
        };

        let footer = self.render_load_popover_actions(load, target, show_details, has_logs, cx);

        let card = div()
            .id("load-status-popover")
            .test_support()
            .aria_label(format!("Board loader details: {}", load.header_title()))
            .w(px(340.))
            .occlude()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .font_family(theme.font_family.clone())
            .text_xs()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(if matches!(load.outcome, LoadOutcome::Failed { .. }) {
                theme.danger.alpha(0.75)
            } else if matches!(load.outcome, LoadOutcome::Succeeded { .. }) {
                accent.alpha(0.7)
            } else {
                theme.border
            })
            .rounded(theme.radius)
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if !trigger.contains(&event.position) {
                    if let Some(load) = this.load_status.as_mut() {
                        load.popover_open = false;
                    }
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .font_semibold()
                                    .text_sm()
                                    .child(div().size(px(8.)).rounded_full().bg(accent).flex_none())
                                    .child(load.header_title()),
                            )
                            .when(!meta_line.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_color(theme.muted_foreground)
                                        .child(meta_line),
                                )
                            }),
                    )
                    .child(
                        Button::new("load-popover-collapse")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label("Hide loader details")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(load) = this.load_status.as_mut() {
                                    load.popover_open = false;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(body)
            .child(footer);

        deferred(
            anchored()
                .attach(trigger, Anchor::TopRight)
                .anchor(Anchor::BottomRight)
                .child(div().pb_1().child(card)),
        )
        .with_priority(1)
    }

    fn render_load_popover_actions(
        &self,
        load: &LoadUiState,
        target: LoadTarget,
        show_details: bool,
        has_logs: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut actions = div().flex().items_center().justify_end().gap_2().pt_1();

        match &load.outcome {
            LoadOutcome::Running => {
                if load.can_cancel() {
                    actions = actions.child(
                        Button::new("load-popover-cancel")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_job(cx))),
                    );
                } else {
                    actions = actions.child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child("Writing hardware…"),
                    );
                }
            }
            LoadOutcome::Succeeded { .. } => {
                if has_logs {
                    actions = actions.child(
                        Button::new("load-popover-details")
                            .ghost()
                            .small()
                            .label(if show_details {
                                "Hide details"
                            } else {
                                "Details"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(load) = this.load_status.as_mut() {
                                    load.show_details = !load.show_details;
                                }
                                cx.notify();
                            })),
                    );
                }
                actions = actions
                    .child(
                        Button::new("load-popover-dismiss")
                            .ghost()
                            .small()
                            .label("Dismiss")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.load_status = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("load-popover-serial")
                            .primary()
                            .small()
                            .label("Serial Terminal")
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(load) = this.load_status.as_mut() {
                                    load.popover_open = false;
                                }
                                this.open_serial_terminal(window, cx);
                            })),
                    );
            }
            LoadOutcome::Failed { kind, .. } => {
                if matches!(kind, LoadFailureKind::Hardware | LoadFailureKind::Other) {
                    actions = actions.child(
                        Button::new("load-popover-details")
                            .ghost()
                            .small()
                            .label(if show_details {
                                "Hide details"
                            } else {
                                "Details"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(load) = this.load_status.as_mut() {
                                    load.show_details = !load.show_details;
                                }
                                cx.notify();
                            })),
                    );
                }
                actions = actions.child(
                    Button::new("load-popover-dismiss")
                        .ghost()
                        .small()
                        .label("Dismiss")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.load_status = None;
                            cx.notify();
                        })),
                );
                match kind {
                    LoadFailureKind::MissingBitstream => {
                        actions = actions.child(
                            Button::new("load-popover-build-and-load")
                                .primary()
                                .small()
                                .label("Build & Load")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if let Some(load) = this.load_status.as_mut() {
                                        load.popover_open = false;
                                    }
                                    this.start_build_and_load(target, window, cx);
                                })),
                        );
                    }
                    LoadFailureKind::UnsupportedRam => {
                        actions = actions.child(
                            Button::new("load-popover-load-flash")
                                .primary()
                                .small()
                                .label("Load to Flash")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.start_load(LoadTarget::Flash, window, cx);
                                })),
                        );
                    }
                    LoadFailureKind::NoBoardSelected => {
                        actions = actions.child(
                            Button::new("load-popover-pick-board")
                                .primary()
                                .small()
                                .label("Choose Board")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(load) = this.load_status.as_mut() {
                                        load.popover_open = false;
                                    }
                                    this.board_picker_open = true;
                                    cx.notify();
                                })),
                        );
                    }
                    LoadFailureKind::NoBoard
                    | LoadFailureKind::Hardware
                    | LoadFailureKind::Other => {
                        actions = actions.child(
                            Button::new("load-popover-retry")
                                .primary()
                                .small()
                                .label("Retry")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.start_load(target, window, cx);
                                })),
                        );
                    }
                }
            }
            LoadOutcome::Cancelled => {
                actions = actions
                    .child(
                        Button::new("load-popover-dismiss")
                            .ghost()
                            .small()
                            .label("Dismiss")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.load_status = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("load-popover-retry")
                            .primary()
                            .small()
                            .label("Retry")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_load(target, window, cx);
                            })),
                    );
            }
        }

        actions
    }

    fn render_board_pill(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let current_board = {
            let session = self.shared.session.borrow();
            let session = session.as_ref()?;
            session.info.board
        };
        let theme = cx.theme();
        let hover_bg = theme.muted;
        let bounds_cell = self.board_pill_bounds.clone();
        let label = current_board
            .map(|board| board.name().to_owned())
            .unwrap_or_else(|| "Select board".to_owned());
        let aria = match current_board {
            Some(board) => format!("Target board: {}", board.name()),
            None => "Target board: None selected".to_owned(),
        };

        Some(
            div()
                .id("status-bar-board-pill")
                .test_support()
                .aria_label(aria)
                .relative()
                .flex_none()
                .flex()
                .items_center()
                .gap_1p5()
                .h(rems(1.2))
                .px_2()
                .rounded_sm()
                .border_1()
                .border_color(if self.board_picker_open {
                    theme.primary
                } else {
                    theme.border
                })
                .bg(if self.board_picker_open {
                    theme.muted
                } else {
                    theme.background
                })
                .text_color(if current_board.is_some() {
                    theme.foreground
                } else {
                    theme.warning
                })
                .cursor_pointer()
                .hover(move |pill| pill.bg(hover_bg))
                .tooltip(|window, cx| {
                    Tooltip::new("Target board · Click to switch").build(window, cx)
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(load) = this.load_status.as_mut() {
                        load.popover_open = false;
                    }
                    this.board_picker_open = !this.board_picker_open;
                    cx.notify();
                }))
                .child(
                    div()
                        .size(px(6.))
                        .rounded_sm()
                        .bg(if current_board.is_some() {
                            theme.primary
                        } else {
                            theme.warning
                        })
                        .flex_none(),
                )
                .child(div().whitespace_nowrap().child(label))
                .child(div().text_color(theme.muted_foreground).child("▾"))
                .child(
                    canvas(
                        move |bounds, _, _| {
                            bounds_cell.set(bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                ),
        )
    }

    fn render_board_picker_popover(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let hover_bg = theme.muted;
        let current_board = self
            .shared
            .session
            .borrow()
            .as_ref()
            .and_then(|session| session.info.board);
        let trigger = {
            let measured = self.board_pill_bounds.get();
            if measured.size.width > px(0.) {
                measured
            } else {
                fallback_anchor_bounds(window, px(72.))
            }
        };

        let rows = BOARD_DISPLAY_ORDER
            .into_iter()
            .map(|board| {
                let selected = current_board == Some(board);
                let disabled_reason = self.board_switch_disabled_reason(board);
                let is_disabled = disabled_reason.is_some() && !selected;
                let family = family_label(board.family());
                let row_id = SharedString::from(format!("board-picker-option-{}", board_slug(board)));
                let aria_label = match &disabled_reason {
                    Some(reason) if !selected => format!("{} — unavailable: {reason}", board.name()),
                    _ if selected => format!("{} (selected)", board.name()),
                    _ => board.name().to_owned(),
                };

                let base = div()
                    .id(row_id)
                    .test_support()
                    .aria_label(aria_label)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_2p5()
                    .py_1()
                    .rounded_sm()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .w(px(12.))
                                    .flex_none()
                                    .text_color(theme.primary)
                                    .child(if selected { "✓" } else { "" }),
                            )
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .when(selected, |el| el.font_semibold())
                                    .text_color(if is_disabled {
                                        theme.muted_foreground.alpha(0.55)
                                    } else {
                                        theme.popover_foreground
                                    })
                                    .child(board.name()),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(if is_disabled {
                                theme.muted_foreground.alpha(0.45)
                            } else {
                                theme.muted_foreground
                            })
                            .child(family),
                    );

                if let Some(reason) = disabled_reason.filter(|_| !selected) {
                    base.cursor_default()
                        .hover(move |row| row.bg(hover_bg.alpha(0.35)))
                        .tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
                        .into_any_element()
                } else {
                    base.cursor_pointer()
                        .hover(move |row| row.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.board_picker_open = false;
                            this.request_board_change(board, window, cx);
                            cx.notify();
                        }))
                        .into_any_element()
                }
            })
            .collect::<Vec<_>>();

        let card = div()
            .id("board-picker-popover")
            .test_support()
            .aria_label("Target board picker")
            .w(px(276.))
            .occlude()
            .flex()
            .flex_col()
            .gap_0p5()
            .p_1p5()
            .font_family(theme.font_family.clone())
            .text_xs()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if !trigger.contains(&event.position) {
                    this.board_picker_open = false;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2p5()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .mb_0p5()
                    .child(div().font_semibold().child("Target Board"))
                    .child(div().text_color(theme.muted_foreground).child("FPGA")),
            )
            .children(rows);

        deferred(
            anchored()
                .attach(trigger, Anchor::TopRight)
                .anchor(Anchor::BottomRight)
                .child(div().pb_1().child(card)),
        )
        .with_priority(1)
    }
}

pub(crate) fn board_slug(board: Board) -> &'static str {
    match board {
        Board::Au => "au",
        Board::AuPlus => "au-plus",
        Board::AuV2T35 => "au-v2-35t",
        Board::AuV2T50 => "au-v2-50t",
        Board::Cu => "cu",
        Board::CuV2 => "cu-v2",
        Board::PtV2T100 => "pt-v2-100t",
        Board::PtV2T200 => "pt-v2-200t",
    }
}
