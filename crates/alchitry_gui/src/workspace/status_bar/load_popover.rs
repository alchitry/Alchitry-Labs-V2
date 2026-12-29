use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{ActiveTheme, IconName, Sizable, tooltip::Tooltip},
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    services::jobs::{LoadFailureKind, LoadTarget},
    ui::{
        LabsButtonExt, ghost_button, icon_button, input_well_background, popup_shadow,
        primary_button, recessed_container_shadow,
    },
    workspace::{
        WorkspaceShell,
        load_status::{
            LoadOutcome, LoadStageKind, LoadUiState, StageStatus, format_bytes, format_duration,
        },
        toolbar::load_action_state,
    },
};

use super::{fallback_anchor_bounds, status_bar_pill_shadows};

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

impl WorkspaceShell {
    pub(super) fn render_load_pill(
        &self,
        load: &LoadUiState,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let is_dark = theme.is_dark();
        let accent = state_color(&load.outcome, !load.warnings.is_empty(), cx);
        let label = load.pill_label();
        let bounds_cell = self.load_pill_bounds.clone();
        let hover_bg = if load.popover_open {
            theme.button_secondary_active
        } else {
            theme.button_secondary_hover
        };
        let (pill_shadows, pressed) =
            status_bar_pill_shadows(is_dark, load.popover_open, Some(accent));

        let micro_progress = load.is_running().then(|| {
            let active = load.active_stage();
            let progress = active.and_then(|(_, stage)| stage.progress);
            let bar = div()
                .w(px(44.))
                .h(px(5.))
                .rounded_full()
                .bg(input_well_background(is_dark, false, false, false))
                .shadow(recessed_container_shadow(is_dark))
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
            .h(rems(1.75))
            .px_2p5()
            .rounded_sm()
            .bg(if load.popover_open {
                theme.button_secondary_active
            } else {
                theme.button_secondary
            })
            .shadow(pill_shadows)
            .text_color(if matches!(load.outcome, LoadOutcome::Failed { .. }) {
                theme.danger
            } else {
                theme.foreground
            })
            .cursor_pointer()
            .hover(move |pill| pill.bg(hover_bg))
            .active(move |pill| pill.shadow(pressed))
            .tooltip(|window, cx| {
                Tooltip::new("Click to inspect board loader progress").build(window, cx)
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.board_picker_open = false;
                this.backend_picker_open = false;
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

    pub(super) fn render_load_popover(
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
        let meta_left = meta_parts.join(" · ");
        let meta_duration = (load.is_running()
            || matches!(load.outcome, LoadOutcome::Succeeded { .. }))
        .then(|| format_duration(load.elapsed()));

        let target = load.target;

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
                .child(
                    div()
                        .text_color(theme.danger)
                        .font_semibold()
                        .child(summary),
                )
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
                    StageStatus::Done => {
                        if stage.kind == LoadStageKind::ReadingFlashId {
                            stage.meta.clone().unwrap_or_else(|| "Done".to_owned())
                        } else {
                            "Done".to_owned()
                        }
                    }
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
                let row_aria = if right_text.is_empty() {
                    stage.label.clone()
                } else {
                    format!("{}: {right_text}", stage.label)
                };
                div()
                    .id(("load-stage-row", index))
                    .test_support()
                    .aria_label(row_aria)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_0p5()
                    .child(
                        div()
                            .flex_1()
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
                        .map(|(index, _)| {
                            format!("Step {} of {}", index + 1, load.stages.len().max(1))
                        })
                        .unwrap_or_else(|| "Working…".to_owned());
                    let caption_right = if let Some((current, total)) = progress {
                        let pct = ((current as u128 * 100) / total.max(1) as u128).min(100);
                        if total >= 1024 {
                            format!(
                                "{} / {} ({pct}%)",
                                format_bytes(current),
                                format_bytes(total)
                            )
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
                                    .h(px(7.))
                                    .rounded_full()
                                    .bg(input_well_background(theme.is_dark(), false, false, false))
                                    .shadow(recessed_container_shadow(theme.is_dark()))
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
                                    .id("load-popover-progress-caption")
                                    .test_support()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .text_color(theme.muted_foreground)
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(caption_left),
                                    )
                                    .child(
                                        div()
                                            .id("load-popover-progress-stats")
                                            .test_support()
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .child(caption_right),
                                    ),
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
                                .h(px(7.))
                                .rounded_full()
                                .bg(input_well_background(theme.is_dark(), false, false, false))
                                .shadow(recessed_container_shadow(theme.is_dark()))
                                .overflow_hidden()
                                .child(div().h_full().w_full().bg(accent).rounded_full()),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_color(theme.muted_foreground)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(message.clone()),
                                )
                                .child(div().flex_none().whitespace_nowrap().child("100%")),
                        ),
                ),
                LoadOutcome::Failed { summary, .. } => Some(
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
                        ),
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

            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().flex().flex_col().gap_0p5().children(stage_rows))
                .children(progress_block)
                .children(warnings_block)
                .into_any_element()
        };

        let footer = self.render_load_popover_actions(load, target, cx);

        let card = div()
            .id("load-status-popover")
            .test_support()
            .aria_label(format!("Board loader details: {}", load.header_title()))
            .w(px(380.))
            .occlude()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .font_family(theme.font_family.clone())
            .text_sm()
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
            .shadow(popup_shadow(theme.is_dark()))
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
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .font_semibold()
                                    .text_sm()
                                    .child(div().size(px(8.)).rounded_full().bg(accent).flex_none())
                                    .child(load.header_title()),
                            )
                            .child(
                                icon_button(
                                    "load-popover-collapse",
                                    IconName::Close,
                                    "Hide loader details",
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        if let Some(load) = this.load_status.as_mut() {
                                            load.popover_open = false;
                                        }
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .when(!meta_left.is_empty() || meta_duration.is_some(), |header| {
                        header.child(
                            div()
                                .id("load-popover-meta-line")
                                .test_support()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_color(theme.muted_foreground)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(meta_left),
                                )
                                .when_some(meta_duration, |row, duration| {
                                    row.child(div().flex_none().whitespace_nowrap().child(duration))
                                }),
                        )
                    }),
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
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut actions = div().flex().items_center().justify_end().gap_2().pt_1();
        let (project_open, current_board) = {
            let session = self.shared.session.borrow();
            (
                session.is_some(),
                session.as_ref().and_then(|s| s.info.board),
            )
        };
        let job_running = self.active_job.is_some();
        let board_snapshot = self.board_connections.read(cx).snapshot();
        let (flash_disabled, flash_tooltip) = load_action_state(
            LoadTarget::Flash,
            project_open,
            current_board,
            job_running,
            board_snapshot,
        );
        let (retry_disabled, retry_tooltip) = load_action_state(
            target,
            project_open,
            current_board,
            job_running,
            board_snapshot,
        );

        match &load.outcome {
            LoadOutcome::Running => {
                if load.can_cancel() {
                    actions = actions.child(
                        ghost_button("load-popover-cancel", "Cancel")
                            .small()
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
                actions = actions.child(
                    ghost_button("load-popover-dismiss", "Dismiss")
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.load_status = None;
                            cx.notify();
                        })),
                );
            }
            LoadOutcome::Failed { kind, .. } => {
                actions = actions.child(
                    ghost_button("load-popover-dismiss", "Dismiss")
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.load_status = None;
                            cx.notify();
                        })),
                );
                match kind {
                    LoadFailureKind::MissingBitstream => {
                        actions = actions.child(
                            primary_button("load-popover-build-and-load", "Build & Load", cx)
                                .small()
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
                            primary_button("load-popover-load-flash", "Load to Flash", cx)
                                .small()
                                .disabled_flat(flash_disabled)
                                .when(flash_disabled, |btn| btn.tooltip(flash_tooltip.clone()))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.start_load(LoadTarget::Flash, window, cx);
                                })),
                        );
                    }
                    LoadFailureKind::NoBoardSelected => {
                        actions = actions.child(
                            primary_button("load-popover-pick-board", "Choose Board", cx)
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(load) = this.load_status.as_mut() {
                                        load.popover_open = false;
                                    }
                                    this.backend_picker_open = false;
                                    this.board_picker_open = true;
                                    cx.notify();
                                })),
                        );
                    }
                    LoadFailureKind::NoBoard
                    | LoadFailureKind::Hardware
                    | LoadFailureKind::Other => {
                        actions = actions.child(
                            primary_button("load-popover-retry", "Retry", cx)
                                .small()
                                .disabled_flat(retry_disabled)
                                .when(retry_disabled, |btn| btn.tooltip(retry_tooltip.clone()))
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
                        ghost_button("load-popover-dismiss", "Dismiss")
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.load_status = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        primary_button("load-popover-retry", "Retry", cx)
                            .small()
                            .disabled_flat(retry_disabled)
                            .when(retry_disabled, |btn| btn.tooltip(retry_tooltip.clone()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_load(target, window, cx);
                            })),
                    );
            }
        }

        actions
    }
}
