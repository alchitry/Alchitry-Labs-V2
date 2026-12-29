mod backend_picker;
mod board_picker;
mod load_popover;

use alchitry_diagnostics::Severity;
use gpui_kit::{
    base::TestSupportExt,
    component::{ActiveTheme, Icon, IconName},
    *,
};

use crate::{
    ui::{pressed_button_shadow, raised_button_shadow},
    workspace::WorkspaceShell,
};

/// A dull red that flags the frame time indicator when a frame was dropped.
const DROPPED_FRAME_COLOR: Hsla = hsla(0.0, 0.45, 0.45, 1.0);

pub(super) fn status_bar_pill_shadows(
    is_dark: bool,
    open: bool,
    accent: Option<Hsla>,
) -> (Vec<BoxShadow>, Vec<BoxShadow>) {
    let mut base = if open {
        pressed_button_shadow(is_dark)
    } else {
        raised_button_shadow(is_dark)
    };
    let mut active = pressed_button_shadow(is_dark);
    if let Some(accent) = accent {
        let bar = BoxShadow::new(px(0.), px(-2.), accent)
            .blur_radius(px(0.))
            .inset();
        base.push(bar.clone());
        active.push(bar);
    }
    (base, active)
}

pub(super) fn fallback_anchor_bounds(window: &Window, right_offset: Pixels) -> Bounds<Pixels> {
    let viewport = window.viewport_size();
    Bounds::new(
        point(
            (viewport.width - right_offset).max(px(16.)),
            (viewport.height - px(44.)).max(px(16.)),
        ),
        size(px(1.), px(1.)),
    )
}

impl WorkspaceShell {
    fn active_editor_cursor(&self, window: &Window, cx: &App) -> Option<(usize, usize, usize)> {
        let area = self.dock_area.read(cx);
        let panel = self
            .editor_panels
            .iter()
            .filter(|entry| {
                area.panel(gpui_kit::component::dock::PanelId::from(
                    entry.panel.entity_id(),
                ))
                .is_some()
            })
            .find(|entry| {
                entry
                    .panel
                    .read(cx)
                    .editor
                    .focus_handle(cx)
                    .contains_focused(window, cx)
            })
            .or_else(|| {
                let active = (*self.shared.active_file.borrow())?;
                self.editor_panels.iter().find(|entry| {
                    area.panel(gpui_kit::component::dock::PanelId::from(
                        entry.panel.entity_id(),
                    ))
                    .is_some()
                        && entry.panel.read(cx).file == active
                })
            })
            .map(|entry| entry.panel.clone())?;
        Some(panel.read(cx).cursor_status(cx))
    }

    fn render_diagnostics_pill(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.shared.session.borrow().is_none() {
            return None;
        }
        let (errors, warnings) = {
            let diagnostics = self.shared.diagnostics.borrow();
            let mut errors = 0usize;
            let mut warnings = 0usize;
            for diagnostic in diagnostics.iter() {
                match diagnostic.severity {
                    Severity::Error => errors += 1,
                    Severity::Warning => warnings += 1,
                    Severity::Info => {}
                }
            }
            (errors, warnings)
        };
        let theme = cx.theme();
        let is_dark = theme.is_dark();
        let hover_bg = theme.button_secondary_hover;
        let error_color = if errors > 0 {
            theme.danger
        } else {
            theme.muted_foreground
        };
        let warning_color = if warnings > 0 {
            theme.warning
        } else {
            theme.muted_foreground
        };
        let accent = if errors > 0 {
            Some(theme.danger)
        } else if warnings > 0 {
            Some(theme.warning)
        } else {
            None
        };
        let (pill_shadows, pressed) = status_bar_pill_shadows(is_dark, false, accent);
        let aria = format!(
            "Diagnostics: {errors} {}, {warnings} {}",
            if errors == 1 { "error" } else { "errors" },
            if warnings == 1 { "warning" } else { "warnings" },
        );
        let tooltip_text = format!(
            "{errors} {}, {warnings} {} · Click to open Project Summary",
            if errors == 1 { "error" } else { "errors" },
            if warnings == 1 { "warning" } else { "warnings" },
        );

        Some(
            div()
                .id("status-bar-diagnostics-pill")
                .test_support()
                .aria_label(aria)
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .h(rems(1.75))
                .px_2()
                .rounded_sm()
                .bg(theme.button_secondary)
                .shadow(pill_shadows)
                .cursor_pointer()
                .hover(move |pill| pill.bg(hover_bg))
                .active(move |pill| pill.shadow(pressed))
                .tooltip(move |window, cx| {
                    crate::ui::labs_tooltip(tooltip_text.clone(), window, cx)
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(load) = this.load_status.as_mut() {
                        load.popover_open = false;
                    }
                    this.board_picker_open = false;
                    this.backend_picker_open = false;
                    this.focus_summary_panel(window, cx);
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_color(error_color)
                        .child(
                            Icon::new(IconName::CircleX)
                                .size(rems(0.85))
                                .text_color(error_color),
                        )
                        .child(div().whitespace_nowrap().child(errors.to_string())),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_color(warning_color)
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size(rems(0.85))
                                .text_color(warning_color),
                        )
                        .child(div().whitespace_nowrap().child(warnings.to_string())),
                ),
        )
    }

    fn render_timing_pill(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.shared.session.borrow().is_none() {
            return None;
        }
        let last_build = self.shared.last_build.borrow();
        let timing = match last_build.as_ref() {
            Some(crate::workspace::BuildState::Succeeded { timing, .. })
            | Some(crate::workspace::BuildState::Previous { timing, .. }) => timing.as_ref(),
            _ => None,
        }?;
        let theme = cx.theme();
        let multi_clock = timing.has_multiple_clocks();
        let clock_count = timing.clocks.len();
        let (accent, is_failed, label, tooltip_text) = match timing.status {
            alchitry_build::TimingStatus::Failed => {
                let failing = timing.total_failing_endpoints();
                let wns = timing.wns_ns.map(|w| format!("{w:+.2} ns"));
                if multi_clock {
                    let mut details = vec![format!("{clock_count} clock domains")];
                    if let Some(wns) = wns {
                        details.push(format!("WNS {wns}"));
                    }
                    if failing > 0 {
                        details.push(format!("{failing} failing"));
                    }
                    let label = "Timing Failed".to_owned();
                    let tip = format!(
                        "Timing failed ({}) · Click to open Timing Analyzer",
                        details.join(", ")
                    );
                    (theme.danger, true, label, tip)
                } else {
                    let wns_str = wns.unwrap_or_else(|| "Failed".to_owned());
                    let label = if failing > 0 {
                        format!("WNS {wns_str} · {failing} failing")
                    } else {
                        format!("Timing Failed · {wns_str}")
                    };
                    let tip = format!("{label} · Click to open Timing Analyzer");
                    (theme.danger, true, label, tip)
                }
            }
            alchitry_build::TimingStatus::MetWithWarning => {
                let label = if multi_clock {
                    "Timing Marginal".to_owned()
                } else {
                    let metric = timing
                        .estimated_fmax_mhz()
                        .map(|f| format!("{f:.1} MHz"))
                        .or_else(|| timing.wns_ns.map(|w| format!("WNS {w:+.2} ns")))
                        .unwrap_or_else(|| "Timing".to_owned());
                    format!("{metric} · Marginal")
                };
                let tip = timing.marginal_warning.clone().unwrap_or_else(|| {
                    if multi_clock {
                        format!(
                            "Marginal timing across {clock_count} clock domains · Click to open Timing Analyzer"
                        )
                    } else {
                        "Marginal timing · Click to open Timing Analyzer".to_owned()
                    }
                });
                (theme.warning, false, label, tip)
            }
            _ if timing.is_failed() => {
                if multi_clock {
                    let label = "Timing Failed".to_owned();
                    let tip = match timing.wns_ns {
                        Some(wns) => format!(
                            "Timing failed ({clock_count} clock domains, WNS {wns:+.2} ns) · Click to open Timing Analyzer"
                        ),
                        None => format!(
                            "Timing failed ({clock_count} clock domains) · Click to open Timing Analyzer"
                        ),
                    };
                    (theme.danger, true, label, tip)
                } else {
                    let label = timing
                        .wns_ns
                        .map(|w| format!("WNS {w:+.2} ns"))
                        .unwrap_or_else(|| "Timing Failed".to_owned());
                    let tip = format!("{label} · Click to open Timing Analyzer");
                    (theme.danger, true, label, tip)
                }
            }
            alchitry_build::TimingStatus::Unknown if !timing.constraints_met => {
                let label = "Unconstrained".to_owned();
                let tip = "No clock timing constraints reported · Click to open Timing Analyzer"
                    .to_owned();
                (theme.muted_foreground, false, label, tip)
            }
            _ => {
                if multi_clock {
                    let label = "Timing Passed".to_owned();
                    let tip = match timing.wns_ns {
                        Some(wns) => format!(
                            "Timing passed across {clock_count} clock domains (WNS {wns:+.2} ns) · Click to open Timing Analyzer"
                        ),
                        None => format!(
                            "Timing passed across {clock_count} clock domains · Click to open Timing Analyzer"
                        ),
                    };
                    (theme.success, false, label, tip)
                } else {
                    let label = match (timing.estimated_fmax_mhz(), timing.wns_ns) {
                        (Some(fmax), Some(wns)) => format!("{fmax:.1} MHz ({wns:+.2} ns)"),
                        (Some(fmax), None) => format!("{fmax:.1} MHz"),
                        (None, Some(wns)) => format!("WNS {wns:+.2} ns"),
                        (None, None) => "Timing Passed".to_owned(),
                    };
                    let tip = format!("Timing passed: {label} · Click to open Timing Analyzer");
                    (theme.success, false, label, tip)
                }
            }
        };

        let is_dark = theme.is_dark();
        let hover_bg = theme.button_secondary_hover;
        let (pill_shadows, pressed) = status_bar_pill_shadows(is_dark, false, Some(accent));

        Some(
            div()
                .id("status-bar-timing-pill")
                .test_support()
                .aria_label(format!("Timing: {label}"))
                .flex_none()
                .flex()
                .items_center()
                .gap_1p5()
                .h(rems(1.75))
                .px_2p5()
                .rounded_sm()
                .bg(theme.button_secondary)
                .shadow(pill_shadows)
                .text_color(if is_failed {
                    theme.danger
                } else {
                    theme.foreground
                })
                .cursor_pointer()
                .hover(move |pill| pill.bg(hover_bg))
                .active(move |pill| pill.shadow(pressed))
                .tooltip(move |window, cx| {
                    crate::ui::labs_tooltip(tooltip_text.clone(), window, cx)
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(load) = this.load_status.as_mut() {
                        load.popover_open = false;
                    }
                    this.board_picker_open = false;
                    this.backend_picker_open = false;
                    this.open_timing_panel(window, cx);
                    cx.notify();
                }))
                .child(div().size(px(7.)).rounded_full().bg(accent).flex_none())
                .child(div().whitespace_nowrap().child(label)),
        )
    }

    pub(in crate::workspace) fn render_status_bar(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let mono_font = theme.mono_font_family.clone();
        let status_bar_border = theme.status_bar_border;
        let status_bar_bg = theme.status_bar;
        let muted_fg = theme.muted_foreground;

        let show_fps = self.settings_store.settings().show_fps;
        let fps_indicator = show_fps.then(|| {
            let fps = self.displayed_fps.label();
            let fps_tooltip = self.displayed_fps.tooltip();
            let fps_color = if self.displayed_fps.dropped {
                DROPPED_FRAME_COLOR
            } else {
                muted_fg
            };
            div()
                .id("frame-rate-indicator")
                .test_support()
                .flex_none()
                .flex()
                .justify_end()
                .w(rems(3.75))
                .whitespace_nowrap()
                .font_family(mono_font.clone())
                .text_color(fps_color)
                .aria_label(fps.clone())
                .tooltip(move |window, cx| crate::ui::labs_tooltip(fps_tooltip.clone(), window, cx))
                .child(fps)
        });

        let cursor_pill =
            self.active_editor_cursor(window, cx)
                .map(|(line, col, selected_chars)| {
                    let label = format!("Ln {line}, Col {col}");
                    let aria = format!("Cursor position: {label}");
                    let tooltip_text = if selected_chars > 0 {
                        format!("Line {line}, Column {col} ({selected_chars} selected)")
                    } else {
                        format!("Line {line}, Column {col}")
                    };
                    div()
                        .id("status-bar-cursor-position")
                        .test_support()
                        .aria_label(aria)
                        .flex_none()
                        .flex()
                        .items_center()
                        .h(rems(1.75))
                        .px_2()
                        .rounded_sm()
                        .whitespace_nowrap()
                        .font_family(mono_font.clone())
                        .text_color(muted_fg)
                        .tooltip(move |window, cx| {
                            crate::ui::labs_tooltip(tooltip_text.clone(), window, cx)
                        })
                        .child(label)
                });

        let diagnostics_pill = self.render_diagnostics_pill(cx);
        let timing_pill = self.render_timing_pill(cx);
        let load_pill = self
            .load_status
            .as_ref()
            .map(|load| self.render_load_pill(load, cx));
        let backend_pill = self.render_backend_pill(cx);
        let board_pill = self.render_board_pill(cx);

        let load_popover = self
            .load_status
            .as_ref()
            .filter(|load| load.popover_open)
            .map(|load| self.render_load_popover(load, window, cx));
        let backend_popover = self
            .backend_picker_open
            .then(|| self.render_backend_picker_popover(window, cx))
            .flatten();
        let board_popover = self
            .board_picker_open
            .then(|| self.render_board_picker_popover(window, cx));

        let status_text = self.shared.status.borrow().replace(['\n', '\r'], " ");

        div()
            .id("workspace-status-bar")
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .h(rems(2.5))
            .px_3()
            .border_t_1()
            .border_color(status_bar_border)
            .bg(status_bar_bg)
            .text_sm()
            .test_support()
            .children(diagnostics_pill)
            .children(timing_pill)
            // The status message (e.g. a build summary) can be long or even
            // multi-line; collapse it onto one line and clip it to the bar so
            // it can never wrap or paint out of the fixed-height status bar.
            .child(
                div()
                    .id("status-bar-message")
                    .test_support()
                    .aria_label(status_text.clone())
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(status_text),
            )
            .children(load_pill)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(cursor_pill)
                    .children(backend_pill)
                    .children(board_pill)
                    .children(fps_indicator),
            )
            .children(load_popover)
            .children(backend_popover)
            .children(board_popover)
    }
}
