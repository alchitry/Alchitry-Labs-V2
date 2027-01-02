//! Capture tab (board controls, trigger rules, live stream meters, embedded
//! waveform canvas, and capture status/toolbar rendering) for the Hardware
//! Debugger panel.

use std::{rc::Rc, sync::Arc};

use alchitry_boards::FpgaFamily;
use alchitry_interface::debugger::{CaptureState, TriggerRule};
use alchitry_waveform::{MAX_EXPANDABLE_BIT_CHILDREN, ValueRadix, format_time_ps};
use gpui_kit::{
    base::{StyledExt as _, TestSupportExt as _},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        menu::PopupMenuItem,
        resizable::{h_resizable, resizable_panel},
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    CaptureRowKey, DebuggerViewTab, HardwareDebuggerPanel,
    canvas::{
        self, DEBUGGER_ROW_HEIGHT_PX, DEBUGGER_RULER_HEIGHT_PX, DebuggerCanvasRow,
        DebuggerWaveformCanvas,
    },
    debugger_toolbar_height, state,
    worker::format_bandwidth_bps,
};
use crate::{
    ui::{
        BoardConnectionControls, BoundsObserver, LabsButtonExt, LabsCheckbox as Checkbox,
        LabsDropdownMenu, MultiSlider, MultiSliderOption, SmoothScrollExt, compact_toggle_button,
        danger_button, dropdown_button, ghost_button, labs_tooltip, primary_button,
        sash_handle_appearance, secondary_button, text_input, toggle_button,
    },
    workspace::actions::BuildProject,
};

const PRE_TRIGGER_PRESETS: &[u8] = &[0, 25, 50, 75, 90];
const BW_DANGER_PCT: f32 = 88.0;
const BW_WARN_PCT: f32 = 65.0;
const RADIX_CHOICES: &[(ValueRadix, &str)] = &[
    (ValueRadix::Hex, "Hex"),
    (ValueRadix::UnsignedDec, "Dec"),
    (ValueRadix::Binary, "Bin"),
    (ValueRadix::Ascii, "ASCII"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DropState {
    Clean,
    Dropping {
        dropped_cycles: u64,
        seq_gaps: u32,
    },
    Dropped {
        dropped_cycles: u64,
        overflow_seen: bool,
        seq_gaps: u32,
    },
    LinkError {
        seq_gaps: u32,
    },
}

impl HardwareDebuggerPanel {
    fn render_stream_meters(
        &self,
        is_streaming_active: bool,
        cx: &Context<Self>,
    ) -> (Option<AnyElement>, Option<AnyElement>) {
        let theme = cx.theme();
        let show_stream_meters =
            self.state.streaming_mode || is_streaming_active || self.stream_telemetry.is_some();
        let telemetry_snapshot = self.stream_telemetry;
        let dropped_total = telemetry_snapshot.map_or(self.last_capture_dropped, |t| {
            t.dropped_cycles.max(self.last_capture_dropped)
        });
        let overflow_seen = telemetry_snapshot.is_some_and(|t| t.overflow_seen)
            || self.live_status.as_ref().is_some_and(|s| s.overflow_seen);
        let has_drops =
            telemetry_snapshot.is_some_and(|t| t.has_drops()) || dropped_total > 0 || overflow_seen;
        let has_link_errors = telemetry_snapshot.is_some_and(|t| t.has_link_errors());
        let seq_gaps = telemetry_snapshot.map_or(0, |t| t.seq_gaps);
        let dropping_now = telemetry_snapshot.is_some_and(|t| t.dropping_now);

        let bandwidth_meter: Option<AnyElement> = show_stream_meters.then(|| {
            let (util_pct, rate_str, bar_color, tooltip_text) = match telemetry_snapshot {
                Some(t) => {
                    let pct = (t.utilization * 100.0).clamp(0.0, 100.0);
                    let color = if t.dropping_now || pct >= BW_DANGER_PCT {
                        theme.danger
                    } else if pct >= BW_WARN_PCT {
                        theme.warning
                    } else {
                        theme.success
                    };
                    let rate = format_bandwidth_bps(t.bytes_per_sec);
                    let max_rate = format_bandwidth_bps(t.max_bytes_per_sec.max(t.bytes_per_sec));
                    let tip = format!(
                        "Link bandwidth: {rate} / {max_rate} ({pct:.0}% used, peak {:.0}%, burst slot fill {:.0}%)\n\
                         FPGA FIFO overflow: {} · Dropped cycles: {} · Link framing gaps: {}",
                        (t.peak_utilization * 100.0).clamp(0.0, 100.0),
                        (t.slot_fill * 100.0).clamp(0.0, 100.0),
                        if overflow_seen { "YES" } else { "no" },
                        dropped_total,
                        t.seq_gaps,
                    );
                    (pct, format!("{pct:.0}% · {rate}"), color, tip)
                }
                None => (
                    0.0_f32,
                    "0% · 0 B/s".to_owned(),
                    theme.muted_foreground,
                    "Live stream link bandwidth utilization (waiting for stream)".to_owned(),
                ),
            };
            let bar_w_px = 52.0_f32;
            let fill_w_px = ((util_pct / 100.0) * bar_w_px).clamp(0.0, bar_w_px);
            let bw_aria = format!("BW {rate_str}");
            div()
                .id("dbg-bandwidth-meter")
                .test_support()
                .aria_label(bw_aria)
                .flex()
                .items_center()
                .gap_1p5()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .border_1()
                .border_color(if dropping_now {
                    theme.danger.alpha(0.5)
                } else {
                    theme.border
                })
                .bg(theme.muted.alpha(0.28))
                .tooltip(move |window, cx| labs_tooltip(tooltip_text.clone(), window, cx))
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child("BW"),
                )
                .child(
                    div()
                        .w(px(bar_w_px))
                        .h(px(7.))
                        .rounded_full()
                        .bg(theme.muted)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(px(fill_w_px))
                                .rounded_full()
                                .bg(bar_color),
                        ),
                )
                .child(
                    div()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .whitespace_nowrap()
                        .text_color(theme.foreground)
                        .child(rate_str),
                )
                .into_any_element()
        });

        let drop_state = if dropping_now {
            DropState::Dropping {
                dropped_cycles: dropped_total,
                seq_gaps,
            }
        } else if has_drops {
            DropState::Dropped {
                dropped_cycles: dropped_total,
                overflow_seen,
                seq_gaps,
            }
        } else if has_link_errors {
            DropState::LinkError { seq_gaps }
        } else {
            DropState::Clean
        };

        let show_drop_indicator = show_stream_meters || drop_state != DropState::Clean;
        let drop_indicator: Option<AnyElement> = show_drop_indicator.then(|| {
            let (label, color, tip) = match drop_state {
                DropState::Dropping {
                    dropped_cycles,
                    seq_gaps,
                } => {
                    let text = if dropped_cycles > 0 {
                        format!("DROPPING · {dropped_cycles} cyc")
                    } else {
                        "DROPPING DATA".to_owned()
                    };
                    let tip = if seq_gaps > 0 {
                        format!(
                            "Data is being dropped: FPGA stream FIFO overflowed (also saw {seq_gaps} link framing gap(s)). Enable RLE/Delta, mask unused signals, or increase Decim ÷."
                        )
                    } else {
                        "Data is being dropped: FPGA stream FIFO overflowed. Enable RLE/Delta, mask unused signals, or increase Decim ÷.".to_owned()
                    };
                    (text, theme.danger, tip)
                }
                DropState::Dropped {
                    dropped_cycles,
                    overflow_seen,
                    seq_gaps,
                } => {
                    let text = if dropped_cycles > 0 {
                        format!("Dropped {dropped_cycles} cyc")
                    } else {
                        "FIFO overflow".to_owned()
                    };
                    (
                        text,
                        theme.danger,
                        format!(
                            "Data loss occurred during capture (FIFO overflow: {}, dropped cycles: {}, link framing gaps: {}).",
                            if overflow_seen { "yes" } else { "no" },
                            dropped_cycles,
                            seq_gaps
                        ),
                    )
                }
                DropState::LinkError { seq_gaps } => (
                    format!("Link err · {seq_gaps}"),
                    theme.warning,
                    format!(
                        "Link framing integrity warning: {seq_gaps} intra-burst micro-frame sequence gap(s) detected (not an FPGA FIFO overflow). Check JTAG cable or lower TCK frequency."
                    ),
                ),
                DropState::Clean => (
                    "0 drops".to_owned(),
                    theme.success,
                    "No dropped cycles, FIFO overflows, or link framing errors detected.".to_owned(),
                ),
            };
            div()
                .id("dbg-drop-indicator")
                .test_support()
                .aria_label(label.clone())
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_full()
                .border_1()
                .border_color(color.alpha(0.45))
                .bg(color.alpha(0.14))
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .font_semibold()
                .whitespace_nowrap()
                .text_color(color)
                .tooltip(move |window, cx| labs_tooltip(tip.clone(), window, cx))
                .child(div().size(px(6.)).rounded_full().bg(color))
                .child(label)
                .into_any_element()
        });

        (bandwidth_meter, drop_indicator)
    }

    pub(super) fn render_capture_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let connected = self.connection.is_some();
        let has_core = self.state.connected_info.is_some();
        let is_streaming_active = matches!(
            self.live_status.as_ref().map(|s| s.state),
            Some(CaptureState::Streaming)
        ) || self.pending_capture_mode == Some(true);
        let is_trigger_armed = matches!(
            self.live_status.as_ref().map(|s| s.state),
            Some(CaptureState::Armed | CaptureState::PostTrigger)
        ) || self.pending_capture_mode == Some(false);
        let is_running = is_streaming_active || is_trigger_armed;
        let masking_enabled = self.state.supports_signal_masking();
        let supports_rle = self.state.supports_rle();
        let supports_stream = self.state.supports_streaming();
        let supports_decim = self.state.supports_decimation();
        let supports_holdoff = self.state.supports_holdoff();
        let supports_more = supports_decim || supports_holdoff;
        let has_wave = self.state.last_waveform.is_some();
        let manifest_cycle_mode = self.state.is_cycle_mode();
        let waveform_cycle_mode = self.state.last_waveform_cycle_mode;

        // Board connection controls (NO transport selector — Xilinx uses JTAG, Cu uses SPI)
        let connection_controls = BoardConnectionControls::new(
            cx.entity(),
            "dbg-device-picker",
            "dbg-connect-toggle",
            "dbg-auto-reconnect-toggle",
            &self.board_connection,
            connected,
            self.auto_reconnect_on_load,
            |panel, device, _, cx| {
                panel.board_connection.select(Some(device));
                cx.notify();
            },
            |panel, window, cx| panel.connect(window, cx),
            |panel, _, cx| panel.disconnect(None, cx),
            |panel, _, cx| panel.toggle_auto_reconnect(cx),
        )
        .render(cx);

        let capture_mode_slider = supports_stream.then(|| {
            let panel = cx.weak_entity();
            MultiSlider::new(
                "dbg-capture-mode-slider",
                vec![
                    MultiSliderOption::new(false, "Trigger", "dbg-mode-trigger")
                        .tooltip("Capture a single triggered buffer"),
                    MultiSliderOption::new(true, "Stream", "dbg-mode-stream")
                        .tooltip("Continuously stream live captures"),
                ],
                self.state.streaming_mode,
                move |streaming, _window, cx| {
                    let _ = panel.update(cx, |this, cx| {
                        if this.state.streaming_mode != streaming {
                            this.state.streaming_mode = streaming;
                            cx.notify();
                        }
                    });
                },
            )
            .disabled(is_running)
            .render(window, cx)
        });

        let arm_or_stop_btn: AnyElement = if is_streaming_active {
            danger_button("dbg-arm-capture", "Stop", cx)
                .flex_shrink_0()
                .disabled_flat(!has_core)
                .icon(Icon::default().path("alchitry/icons/pause.svg"))
                .on_click(cx.listener(|this, _, _, cx| this.stop_capture(cx)))
                .into_any_element()
        } else if is_trigger_armed {
            danger_button("dbg-arm-capture", "Cancel", cx)
                .flex_shrink_0()
                .disabled_flat(!has_core)
                .icon(Icon::default().path("alchitry/icons/close.svg"))
                .on_click(cx.listener(|this, _, _, cx| this.stop_capture(cx)))
                .into_any_element()
        } else {
            primary_button(
                "dbg-arm-capture",
                if self.state.streaming_mode {
                    "Start Stream"
                } else {
                    "Arm"
                },
                cx,
            )
            .flex_shrink_0()
            .disabled_flat(!has_core)
            .icon(Icon::default().path("alchitry/icons/play.svg"))
            .on_click(cx.listener(|this, _, _, cx| this.arm_capture(cx)))
            .into_any_element()
        };

        let force_btn = secondary_button("dbg-force-trigger", "Force Trigger", cx)
            .flex_shrink_0()
            .disabled_flat(!has_core || self.state.streaming_mode || is_streaming_active)
            .on_click(cx.listener(|this, _, _, cx| this.force_trigger(cx)));

        // Single authoritative status pill (no redundant FSM badge + status sentence)
        let (status_text, status_color) = if let Some(err) = &self.last_error {
            (err.clone(), theme.danger)
        } else {
            match self.live_status.as_ref().map(|s| s.state) {
                Some(CaptureState::Armed) => {
                    ("Armed — waiting for trigger".to_owned(), theme.warning)
                }
                Some(CaptureState::PostTrigger) => ("Post-Trigger…".to_owned(), theme.primary),
                Some(CaptureState::Streaming) => {
                    if self.live_status.as_ref().is_some_and(|s| s.overflow_seen) {
                        ("Streaming live (FIFO overflow)".to_owned(), theme.warning)
                    } else {
                        ("Streaming live".to_owned(), theme.success)
                    }
                }
                Some(CaptureState::Done) => {
                    if let Some(samples) = self.last_capture_samples {
                        let dropped = if self.last_capture_dropped > 0 {
                            format!(" ({} dropped)", self.last_capture_dropped)
                        } else {
                            String::new()
                        };
                        (
                            format!("Captured · {samples} samples{dropped}"),
                            theme.success,
                        )
                    } else {
                        ("Done".to_owned(), theme.success)
                    }
                }
                Some(CaptureState::Idle) => {
                    let transport_label = self
                        .connection
                        .as_ref()
                        .map(|c| match c.board.family() {
                            FpgaFamily::Artix7 => "JTAG",
                            FpgaFamily::Ice40 => "SPI",
                        })
                        .unwrap_or("Connected");
                    (format!("Idle · {transport_label}"), theme.muted_foreground)
                }
                _ => {
                    if self.paused_for_load.is_some() {
                        ("Paused for load…".to_owned(), theme.warning)
                    } else if self.reconnecting_after_load {
                        ("Reconnecting…".to_owned(), theme.warning)
                    } else if connected {
                        ("Connecting…".to_owned(), theme.warning)
                    } else {
                        ("Disconnected".to_owned(), theme.muted_foreground)
                    }
                }
            }
        };

        let has_project = self.shared.session.borrow().is_some();
        let leading_controls = self.render_toolbar_leading_controls(has_project, window, cx);
        let capture_toolbar_content = div()
            .flex_none()
            .min_w_full()
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2()
            .pr_2p5()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(connection_controls)
                    .child(div().w(px(1.)).h(px(18.)).flex_none().bg(theme.border))
                    .children(capture_mode_slider)
                    .child(arm_or_stop_btn)
                    .child(force_btn),
            )
            .child(
                div()
                    .id("dbg-fsm-state")
                    .test_support()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2p5()
                    .py_0p5()
                    .rounded_full()
                    .border_1()
                    .border_color(status_color.alpha(0.4))
                    .bg(status_color.alpha(0.14))
                    .text_xs()
                    .font_semibold()
                    .whitespace_nowrap()
                    .text_color(status_color)
                    .child(div().size(px(6.)).rounded_full().bg(status_color))
                    .child(status_text),
            );
        let row1 = div()
            .id("hardware-debugger-toolbar")
            .test_support()
            .relative()
            .w_full()
            .h(debugger_toolbar_height(window))
            .flex_none()
            .flex()
            .flex_row()
            .overflow_hidden()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .font_family(theme.font_family.clone())
            .child(leading_controls)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("dbg-capture-toolbar-scroll")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_row()
                            .overflow_x_scroll()
                            .restrict_scroll_to_axis()
                            .child(capture_toolbar_content)
                            .smooth_scroll(&self.capture_toolbar_scroll)
                            .map_vertical_wheel_to_horizontal(),
                    )
                    .horizontal_scrollbar(self.capture_toolbar_scroll.scroll_handle()),
            );

        let mismatch_banner = self.state.schema_mismatch.then(|| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.danger.alpha(0.12))
                .border_b_1()
                .border_color(theme.danger.alpha(0.35))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.danger)
                        .child("Loaded bitstream does not match build/debug_manifest.json — rebuild and reload to sync signal names."),
                )
                .child(
                    secondary_button("dbg-mismatch-rebuild", "Rebuild", cx)
                        .flex_shrink_0()
                        .on_click(cx.listener(|_, _, window, cx| {
                            window.dispatch_action(Box::new(BuildProject), cx);
                        })),
                )
        });

        let clock_freq_warning = ((has_core || self.state.manifest.is_some())
            && manifest_cycle_mode)
            .then(|| {
                let msg = match self.state.manifest.as_ref() {
                    Some(manifest) => format!(
                        "Clock frequency for '{}' could not be determined from build constraints — displaying waveform in cycles.",
                        manifest.clock_signal
                    ),
                    None => "No build manifest loaded — displaying waveform in cycles.".to_owned(),
                };
                div()
                    .id("dbg-clock-freq-warning")
                    .test_support()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .bg(theme.warning.alpha(0.14))
                    .border_b_1()
                    .border_color(theme.warning.alpha(0.35))
                    .child(div().text_xs().text_color(theme.warning).child(msg))
            });

        // Row 2: Capture options & live depth budget | Waveform navigation
        let current_pre_pct = self.state.pre_trigger_percent;
        let panel_for_pre = cx.entity();
        let pre_trigger_dropdown =
            dropdown_button("dbg-pre-trigger-picker", format!("{current_pre_pct}%"), cx)
                .small()
                .flex_shrink_0()
                .tooltip("Percentage of capture buffer recorded before the trigger")
                .dropdown_menu(move |mut menu, _, _| {
                    for &pct in PRE_TRIGGER_PRESETS {
                        let panel = panel_for_pre.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!("{pct}%"))
                                .checked(pct == current_pre_pct)
                                .on_click(move |_, _, cx| {
                                    panel.update(cx, |this, cx| {
                                        if this.state.pre_trigger_percent != pct {
                                            this.state.pre_trigger_percent = pct;
                                            cx.notify();
                                        }
                                    });
                                }),
                        );
                    }
                    menu
                });

        let depth = self.state.effective_uncompressed_depth();
        let active_bits = self.state.enabled_bit_count();
        let total_bits: usize = self.state.rows.iter().map(|r| r.width as usize).sum();
        let depth_text = if has_core {
            if masking_enabled {
                let base_depth = self
                    .state
                    .connected_info
                    .as_ref()
                    .map_or(1, |i| usize::from(i.ram_depth).max(1));
                let mult = depth as f64 / base_depth as f64;
                if mult > 1.05 {
                    format!("{active_bits}/{total_bits}b active → {depth} samples ({mult:.1}×)")
                } else {
                    format!("{active_bits}/{total_bits}b active → {depth} samples")
                }
            } else {
                format!("{total_bits}b · {depth} samples")
            }
        } else if let Some(ref manifest) = self.state.manifest {
            format!(
                "{}b · {} words (offline)",
                manifest.probe_width, manifest.ram_depth
            )
        } else {
            "No probes built".to_owned()
        };

        let cursor_readout = self.state.last_waveform.as_ref().map(|wave| {
            let vp = self.waveform_viewport.borrow();
            let cur_val = vp.inspect_time_ps();
            if waveform_cycle_mode {
                if let Some(ref_val) = vp.ref_cursor_ps {
                    let delta = cur_val as i128 - ref_val as i128;
                    let sign = if delta >= 0 { "+" } else { "" };
                    format!("C: {cur_val} cyc  ·  Δ: {sign}{delta} cyc")
                } else {
                    format!("C: {cur_val} cyc")
                }
            } else {
                let cur = format_time_ps(cur_val);
                if let Some(delta) = vp.delta_label(wave.clock_period_ps) {
                    format!("C: {cur}  ·  {delta}")
                } else {
                    format!("C: {cur}")
                }
            }
        });

        let (bandwidth_meter, drop_indicator) = self.render_stream_meters(is_streaming_active, cx);

        let row2 = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .when(!self.state.streaming_mode, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("Pre-trigger"),
                                )
                                .child(pre_trigger_dropdown),
                        )
                    })
                    .when(supports_rle, |el| {
                        let rle_on = self.state.rle_enabled;
                        el.child(
                            toggle_button("dbg-toggle-rle", "RLE", rle_on, cx)
                                .small()
                                .tooltip(
                                    "Run-length encode repeated cycles to extend capture depth",
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.rle_enabled = !this.state.rle_enabled;
                                    cx.notify();
                                })),
                        )
                    })
                    .when(supports_more, |el| {
                        el.child(
                            toggle_button("dbg-more-options", "More", self.show_more_options, cx)
                                .small()
                                .tooltip(match (supports_holdoff, supports_decim) {
                                    (true, true) => {
                                        "Configure trigger match-skip holdoff and decimation divider"
                                    }
                                    (true, false) => "Configure trigger match-skip holdoff",
                                    (false, true) => "Configure sample decimation divider",
                                    (false, false) => "",
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_more_options = !this.show_more_options;
                                    cx.notify();
                                })),
                        )
                    })
                    .when(supports_more && self.show_more_options, |el| {
                        let holdoff_invalid = self
                            .holdoff_input
                            .read(cx)
                            .value()
                            .trim()
                            .parse::<u16>()
                            .is_err();
                        let decim_invalid = !self
                            .decim_input
                            .read(cx)
                            .value()
                            .trim()
                            .parse::<u32>()
                            .is_ok_and(|v| v >= 1);
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .when(supports_holdoff, |row| {
                                    row.child(
                                        div()
                                            .id("dbg-holdoff-label")
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .tooltip(|window, cx| {
                                                labs_tooltip(
                                                    "Skip N trigger matches before firing (0 = fire on 1st match)",
                                                    window,
                                                    cx,
                                                )
                                            })
                                            .child("Holdoff"),
                                    )
                                    .child(
                                        div().w(px(64.)).child(
                                            text_input(&self.holdoff_input)
                                                .invalid(holdoff_invalid)
                                                .small(),
                                        ),
                                    )
                                })
                                .when(supports_decim, |row| {
                                    row.child(
                                        div()
                                            .id("dbg-decim-label")
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .when(supports_holdoff, |d| d.pl_1())
                                            .tooltip(|window, cx| {
                                                labs_tooltip(
                                                    "Capture 1 out of every N clock cycles (1 = every cycle)",
                                                    window,
                                                    cx,
                                                )
                                            })
                                            .child("Decim ÷"),
                                    )
                                    .child(div().w(px(60.)).child(
                                        text_input(&self.decim_input).invalid(decim_invalid).small(),
                                    ))
                                }),
                        )
                    })
                    .child(div().w(px(1.)).h(px(16.)).bg(theme.border))
                    .child(
                        div()
                            .id("dbg-depth-readout")
                            .test_support()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(depth_text),
                    )
                    .children(bandwidth_meter)
                    .children(drop_indicator),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(cursor_readout.map(|txt| {
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .pr_1p5()
                            .child(txt)
                    }))
                    .when(self.state.streaming_mode || is_streaming_active, |el| {
                        let follow_on = self.live_follow;
                        el.child(
                            toggle_button("dbg-wave-follow", "Follow", follow_on, cx)
                                .small()
                                .tooltip(
                                    "Oscilloscope live follow — roll zoomed view with latest incoming samples",
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.live_follow = !this.live_follow;
                                    if this.live_follow {
                                        this.canvas_interaction.borrow_mut().stop_momentum();
                                        this.snap_viewport_to_live_edge();
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        ghost_button("dbg-wave-zoom-out", "−")
                            .small()
                            .disabled_flat(!has_wave)
                            .tooltip("Zoom Out")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas_interaction.borrow_mut().stop_momentum();
                                this.waveform_viewport.borrow_mut().zoom_around(0.5, 1.35);
                                cx.notify();
                            })),
                    )
                    .child(
                        ghost_button("dbg-wave-zoom-in", "+")
                            .small()
                            .disabled_flat(!has_wave)
                            .tooltip("Zoom In")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas_interaction.borrow_mut().stop_momentum();
                                this.waveform_viewport.borrow_mut().zoom_around(0.5, 0.72);
                                cx.notify();
                            })),
                    )
                    .child(
                        ghost_button("dbg-wave-fit", "Fit")
                            .small()
                            .disabled_flat(!has_wave)
                            .tooltip("Fit Waveform")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.canvas_interaction.borrow_mut().stop_momentum();
                                this.waveform_viewport.borrow_mut().fit_to_duration();
                                cx.notify();
                            })),
                    )
                    .child(
                        ghost_button("dbg-wave-trigger", "T")
                            .small()
                            .disabled_flat(
                                !has_wave
                                    || self
                                        .state
                                        .last_waveform
                                        .as_ref()
                                        .is_none_or(|w| w.trigger_marker.is_none()),
                            )
                            .tooltip("Jump to Trigger")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.jump_to_trigger(cx);
                            })),
                    )
                    .child(
                        ghost_button("dbg-wave-prev-edge", "‹")
                            .small()
                            .disabled_flat(!has_wave)
                            .tooltip("Previous edge on selected signal")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.jump_edge(false, cx);
                            })),
                    )
                    .child(
                        ghost_button("dbg-wave-next-edge", "›")
                            .small()
                            .disabled_flat(!has_wave)
                            .tooltip("Next edge on selected signal")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.jump_edge(true, cx);
                            })),
                    ),
            );

        // If no probes are loaded at all (neither manifest nor connected core), show clean empty state
        if self.state.rows.is_empty() {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(row1)
                .children(mismatch_banner)
                .children(clock_freq_warning)
                .child(row2)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_6()
                        .child(
                            div()
                                .max_w(px(420.))
                                .p_5()
                                .rounded_md()
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.secondary.alpha(0.25))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_2p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_semibold()
                                        .child("No hardware debugger probes built yet"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("Select signals in Probe Setup, enable Include in Build, and build & load your FPGA to start capturing."),
                                )
                                .child(
                                    div().pt_1().child(
                                        primary_button("dbg-go-to-setup", "Open Probe Setup", cx)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.active_tab = DebuggerViewTab::ProbeSetup;
                                                cx.notify();
                                            })),
                                    ),
                                ),
                        ),
                )
                .into_any_element();
        }

        // Unified Signal Table (left) + Embedded Waveform Canvas (right), locked 1:1 vertically!
        let inspect_ps = self.waveform_viewport.borrow().inspect_time_ps();
        let visual_row_count: usize = self
            .state
            .rows
            .iter()
            .map(|row| {
                let can_expand = row.width > 1 && row.width <= MAX_EXPANDABLE_BIT_CHILDREN;
                if can_expand && self.expanded_capture_signals.contains(&row.lucid_path) {
                    1 + row.width as usize
                } else {
                    1
                }
            })
            .sum();
        let total_content_h = visual_row_count as f32 * DEBUGGER_ROW_HEIGHT_PX;
        let measured_viewport_h = self.capture_list_height.get();
        let visible_h = if measured_viewport_h > 1.0 {
            measured_viewport_h
        } else {
            120.0
        };
        let max_scroll = (total_content_h - visible_h).max(0.0);
        self.capture_max_scroll_y.set(max_scroll);
        self.capture_scroll_y = self.capture_scroll_y.clamp(0.0, max_scroll);
        let scroll_y = self.capture_scroll_y;
        let has_any_trigger = self.state.has_any_trigger();

        let viewport_h = if measured_viewport_h > 1.0 {
            measured_viewport_h
        } else {
            900.0
        };
        let first_visible = (scroll_y / DEBUGGER_ROW_HEIGHT_PX).floor().max(0.0) as usize;
        let visible_count = (viewport_h / DEBUGGER_ROW_HEIGHT_PX).ceil() as usize + 3;
        let last_visible = (first_visible + visible_count).min(visual_row_count);

        let mut canvas_rows = Vec::with_capacity(visual_row_count);
        let mut signal_row_elements: Vec<AnyElement> =
            Vec::with_capacity((last_visible.saturating_sub(first_visible)) + 2);
        if first_visible > 0 {
            signal_row_elements.push(
                div()
                    .h(px(first_visible as f32 * DEBUGGER_ROW_HEIGHT_PX))
                    .flex_none()
                    .into_any_element(),
            );
        }
        let mut visual_row_keys = Vec::with_capacity(visual_row_count);
        let hover_bg = theme.muted.alpha(0.28);
        let wave_arc = self.state.last_waveform.clone();

        for (idx, row) in self.state.rows.iter().enumerate() {
            let row_enabled = !masking_enabled || row.enabled;
            let parent_key = CaptureRowKey::Signal(row.lucid_path.clone());
            let is_selected = self.selected_capture_row.as_ref() == Some(&parent_key);
            let trig_active = row.has_active_trigger();
            let value_radix = row.effective_value_radix();
            let canvas_radix = row.effective_canvas_radix();
            let can_expand = row.width > 1 && row.width <= MAX_EXPANDABLE_BIT_CHILDREN;
            let is_expanded = can_expand && self.expanded_capture_signals.contains(&row.lucid_path);
            let raw_wave_sig = self.state.wave_signal(&row.lucid_path);
            let wave_sig = match (&wave_arc, raw_wave_sig) {
                (Some(wave), Some(sig)) => {
                    Some(self.bit_children_cache.borrow_mut().arc_for(wave, sig))
                }
                _ => None,
            };

            let visual_idx = visual_row_keys.len();
            visual_row_keys.push(parent_key.clone());
            canvas_rows.push(DebuggerCanvasRow {
                signal: wave_sig.clone(),
                bit_index: None,
                radix: canvas_radix,
                signed: row.signed,
                enabled: row_enabled,
                selected: is_selected,
                has_trigger: trig_active,
            });

            if visual_idx >= first_visible && visual_idx < last_visible {
                let radix_label = radix_badge(row.radix);
                let value_text = if has_wave && row_enabled {
                    wave_sig
                        .as_deref()
                        .and_then(|sig| sig.value_at(inspect_ps))
                        .map(|val| val.format(value_radix, row.signed))
                        .unwrap_or_else(|| "—".to_owned())
                } else {
                    "—".to_owned()
                };

                let panel_for_radix = cx.entity();
                let current_radix = row.radix;
                let row_signed = row.signed;
                let row_analog = row.analog;
                let radix_cell: AnyElement = if row.width > 1 {
                    div()
                        .flex()
                        .items_center()
                        .gap_0p5()
                        .child(
                            dropdown_button(("dbg-radix", idx), radix_label, cx)
                                .xsmall()
                                .tooltip("Value display radix")
                                .dropdown_menu(move |mut menu, _, _| {
                                    for &(r, lbl) in RADIX_CHOICES {
                                        let panel = panel_for_radix.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(lbl)
                                                .checked(r == current_radix)
                                                .on_click(move |_, _, cx| {
                                                    panel.update(cx, |this, cx| {
                                                        this.state.set_signal_radix(idx, r);
                                                        cx.notify();
                                                    });
                                                }),
                                        );
                                    }
                                    menu
                                }),
                        )
                        .child(
                            compact_toggle_button(("dbg-signed", idx), "±", row_signed)
                                .tooltip("Interpret as signed (two's complement)")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.toggle_signal_signed(idx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            compact_toggle_button(("dbg-analog", idx), "∿", row_analog)
                                .tooltip("Display as analog waveform")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.toggle_signal_analog(idx);
                                    cx.notify();
                                })),
                        )
                        .into_any_element()
                } else {
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("1b")
                        .into_any_element()
                };

                let trig_cell: AnyElement = if !row.triggerable {
                    div()
                        .id(("dbg-trig", idx))
                        .test_support()
                        .text_xs()
                        .text_color(theme.muted_foreground.alpha(0.5))
                        .tooltip(|window, cx| {
                            labs_tooltip("Not marked triggerable in Probe Setup", window, cx)
                        })
                        .child("—")
                        .into_any_element()
                } else if row.width <= 1 {
                    let trig_label = trigger_rule_badge(row.bit_trigger(0));
                    compact_toggle_button(("dbg-trig", idx), trig_label, trig_active)
                        .tooltip("Cycle trigger rule (—, 0, 1, ↑, ↓, ↕)")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.cycle_trigger_rule(idx);
                            cx.notify();
                        }))
                        .into_any_element()
                } else {
                    let (summary_label, summary_tip) = multibit_trigger_summary(row);
                    let expand_for_trig = row.lucid_path.clone();
                    compact_toggle_button(("dbg-trig", idx), summary_label, trig_active)
                        .tooltip(summary_tip)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.expanded_capture_signals
                                .insert(expand_for_trig.clone());
                            cx.notify();
                        }))
                        .into_any_element()
                };

                let row_bg = if is_selected {
                    theme.primary.alpha(0.10)
                } else if visual_idx % 2 == 1 {
                    theme.muted.alpha(0.14)
                } else {
                    theme.background
                };
                let expand_path = row.lucid_path.clone();
                let click_key = parent_key;
                let expand_control: AnyElement = if can_expand {
                    let chevron = if is_expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    };
                    div()
                        .id(("dbg-row-expand", idx))
                        .test_support()
                        .flex_none()
                        .w(px(14.))
                        .h(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .tooltip(move |window, cx| {
                            crate::ui::labs_tooltip(
                                if is_expanded {
                                    "Collapse bits"
                                } else {
                                    "Expand individual bits"
                                },
                                window,
                                cx,
                            )
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if !this.expanded_capture_signals.remove(&expand_path) {
                                this.expanded_capture_signals.insert(expand_path.clone());
                            }
                            cx.notify();
                        }))
                        .child(
                            Icon::new(chevron)
                                .size(px(11.))
                                .text_color(theme.muted_foreground),
                        )
                        .into_any_element()
                } else {
                    div().flex_none().w(px(14.)).into_any_element()
                };

                signal_row_elements.push(
                    div()
                        .id(("dbg-row", idx))
                        .test_support()
                        .h(px(DEBUGGER_ROW_HEIGHT_PX))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .border_b_1()
                        .border_color(theme.border.alpha(0.35))
                        .bg(row_bg)
                        .when(!row_enabled, |el| el.opacity(0.48))
                        .hover(move |el| el.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected_capture_row = Some(click_key.clone());
                            cx.notify();
                        }))
                        .when(masking_enabled, |el| {
                            let enabled = row.enabled;
                            el.child(
                                div()
                                    .w(px(22.))
                                    .flex()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .child(
                                        Checkbox::new(("dbg-en", idx))
                                            .checked(enabled)
                                            .accessibility_label(format!(
                                                "Enable capture for {}",
                                                row.lucid_path
                                            ))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.state.toggle_signal_enabled(idx);
                                                cx.notify();
                                            })),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_1()
                                .overflow_hidden()
                                .child(expand_control)
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(if row_enabled {
                                            theme.foreground
                                        } else {
                                            theme.muted_foreground
                                        })
                                        .truncate()
                                        .child(row.lucid_path.clone()),
                                )
                                .when(row.width > 1, |el| {
                                    el.child(
                                        div()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .flex_shrink_0()
                                            .child(format!("[{}]", row.width)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .w(px(62.))
                                .flex()
                                .justify_center()
                                .flex_shrink_0()
                                .child(trig_cell),
                        )
                        .child(
                            div()
                                .w(px(118.))
                                .flex()
                                .justify_center()
                                .flex_shrink_0()
                                .child(radix_cell),
                        )
                        .child(
                            div()
                                .w(px(76.))
                                .flex()
                                .justify_end()
                                .flex_shrink_0()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(if has_wave && row_enabled {
                                            theme.foreground
                                        } else {
                                            theme.muted_foreground
                                        })
                                        .truncate()
                                        .child(value_text),
                                ),
                        )
                        .into_any_element(),
                );
            }

            if is_expanded {
                let parent_value_at_inspect = if has_wave && row_enabled {
                    wave_sig.as_deref().and_then(|sig| sig.value_at(inspect_ps))
                } else {
                    None
                };
                for bit in 0..row.width {
                    let bit_key = CaptureRowKey::Bit {
                        path: row.lucid_path.clone(),
                        bit,
                    };
                    let bit_selected = self.selected_capture_row.as_ref() == Some(&bit_key);

                    let bit_rule = row.bit_trigger(bit as usize);
                    let bit_trig_active = bit_rule != TriggerRule::DontCare;
                    let bit_visual_idx = visual_row_keys.len();
                    visual_row_keys.push(bit_key.clone());
                    canvas_rows.push(DebuggerCanvasRow {
                        signal: if row_enabled { wave_sig.clone() } else { None },
                        bit_index: Some(bit),
                        radix: ValueRadix::Binary,
                        signed: false,
                        enabled: row_enabled,
                        selected: bit_selected,
                        has_trigger: bit_trig_active,
                    });

                    if bit_visual_idx < first_visible || bit_visual_idx >= last_visible {
                        continue;
                    }

                    let bit_value_text = parent_value_at_inspect
                        .as_ref()
                        .and_then(|val| val.bit_at(bit as usize))
                        .map(|b| b.as_str().to_owned())
                        .unwrap_or_else(|| "—".to_owned());
                    let bit_trig_label = trigger_rule_badge(bit_rule);
                    let bit_row_bg = if bit_selected {
                        theme.primary.alpha(0.10)
                    } else if bit_visual_idx % 2 == 1 {
                        theme.muted.alpha(0.14)
                    } else {
                        theme.background
                    };
                    let bit_click_key = bit_key;
                    let bit_elem_id = ((idx as u64) << 16) | u64::from(bit);
                    signal_row_elements.push(
                        div()
                            .id(("dbg-bit-row", bit_elem_id))
                            .test_support()
                            .h(px(DEBUGGER_ROW_HEIGHT_PX))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .px_2()
                            .border_b_1()
                            .border_color(theme.border.alpha(0.35))
                            .bg(bit_row_bg)
                            .when(!row_enabled, |el| el.opacity(0.48))
                            .hover(move |el| el.bg(hover_bg))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_capture_row = Some(bit_click_key.clone());
                                cx.notify();
                            }))
                            .when(masking_enabled, |el| {
                                el.child(div().w(px(22.)).flex_shrink_0())
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .pl(px(20.))
                                    .flex()
                                    .items_center()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .text_color(if row_enabled {
                                                theme.foreground.alpha(0.88)
                                            } else {
                                                theme.muted_foreground
                                            })
                                            .truncate()
                                            .child(format!("{}[{bit}]", row.lucid_path)),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(62.))
                                    .flex()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .child(if row.triggerable {
                                        compact_toggle_button(
                                            ("dbg-bit-trig", bit_elem_id),
                                            bit_trig_label,
                                            bit_trig_active,
                                        )
                                        .tooltip("Cycle per-bit trigger rule (—, 0, 1, ↑, ↓, ↕)")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.state.cycle_bit_trigger_rule(idx, bit as usize);
                                            cx.notify();
                                        }))
                                        .into_any_element()
                                    } else {
                                        div()
                                            .id(("dbg-bit-trig", bit_elem_id))
                                            .test_support()
                                            .text_xs()
                                            .text_color(theme.muted_foreground.alpha(0.5))
                                            .tooltip(|window, cx| {
                                                labs_tooltip(
                                                    "Not marked triggerable in Probe Setup",
                                                    window,
                                                    cx,
                                                )
                                            })
                                            .child("—")
                                            .into_any_element()
                                    }),
                            )
                            .child(
                                div()
                                    .w(px(118.))
                                    .flex()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("1b"),
                            )
                            .child(
                                div()
                                    .w(px(76.))
                                    .flex()
                                    .justify_end()
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .text_color(if has_wave && row_enabled {
                                                theme.foreground
                                            } else {
                                                theme.muted_foreground
                                            })
                                            .truncate()
                                            .child(bit_value_text),
                                    ),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        if last_visible < visual_row_count {
            signal_row_elements.push(
                div()
                    .h(px(
                        (visual_row_count - last_visible) as f32 * DEBUGGER_ROW_HEIGHT_PX
                    ))
                    .flex_none()
                    .into_any_element(),
            );
        }

        let capture_list_height = self.capture_list_height.clone();
        let signal_list_pane = div()
            .id("dbg-capture-signal-list")
            .test_support()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .overflow_hidden()
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                this.canvas_interaction.borrow_mut().stop_momentum();
                let delta = event.delta.pixel_delta(px(DEBUGGER_ROW_HEIGHT_PX));
                let max_s = this.capture_max_scroll_y.get();
                this.capture_scroll_y =
                    (this.capture_scroll_y - f32::from(delta.y)).clamp(0.0, max_s);
                cx.notify();
                cx.stop_propagation();
            }))
            .child(
                div()
                    .h(px(DEBUGGER_RULER_HEIGHT_PX))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.muted.alpha(0.35))
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .when(masking_enabled, |el| {
                        el.child(div().w(px(22.)).flex().justify_center().child("En"))
                    })
                    .child(div().flex_1().min_w_0().child("Signal"))
                    .child(
                        div()
                            .w(px(62.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_0p5()
                            .child("Trig")
                            .when(has_any_trigger, |el| {
                                el.child(
                                    ghost_button("dbg-clear-triggers", "×")
                                        .xsmall()
                                        .tooltip("Clear all triggers")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.state.clear_all_triggers();
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(div().w(px(118.)).flex().justify_center().child("Format"))
                    .child(div().w(px(76.)).flex().justify_end().child("Value")),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(BoundsObserver::new(move |bounds| {
                        capture_list_height.set(f32::from(bounds.size.height));
                    }))
                    .child(
                        div()
                            .w_full()
                            .mt(px(-scroll_y))
                            .flex()
                            .flex_col()
                            .children(signal_row_elements),
                    ),
            );

        let panel_for_change = cx.entity().downgrade();
        let on_change = Rc::new(move |cx: &mut App| {
            let _ = panel_for_change.update(cx, |_, cx| cx.notify());
        });
        let panel_for_pan = cx.entity().downgrade();
        let on_user_pan: Option<canvas::CanvasChangeCallback> =
            Some(Rc::new(move |cx: &mut App| {
                let _ = panel_for_pan.update(cx, |this, _| {
                    this.live_follow = false;
                });
            }));
        let panel_for_select = cx.entity().downgrade();
        let keys_for_select = Arc::new(visual_row_keys);
        let on_select_row = Rc::new(move |visual_idx: usize, cx: &mut App| {
            if let Some(key) = keys_for_select.get(visual_idx).cloned() {
                let _ = panel_for_select.update(cx, |this, cx| {
                    this.selected_capture_row = Some(key);
                    cx.notify();
                });
            }
        });
        let panel_for_scroll = cx.entity().downgrade();
        let on_scroll_y = Rc::new(move |delta_y: f32, cx: &mut App| -> bool {
            panel_for_scroll
                .update(cx, |this, cx| {
                    let max_s = this.capture_max_scroll_y.get();
                    let old = this.capture_scroll_y.clamp(0.0, max_s);
                    let next = (old + delta_y).clamp(0.0, max_s);
                    this.capture_scroll_y = next;
                    let moved = (next - old).abs() > 1e-4;
                    if moved {
                        cx.notify();
                    }
                    moved
                })
                .unwrap_or(false)
        });

        let canvas_el = DebuggerWaveformCanvas {
            id: "dbg-waveform-canvas".into(),
            viewport: self.waveform_viewport.clone(),
            wave: self.state.last_waveform.clone(),
            rows: Arc::new(canvas_rows),
            scroll_y,
            cycle_mode: waveform_cycle_mode,
            interaction: self.canvas_interaction.clone(),
            on_change,
            on_user_pan,
            on_select_row,
            on_scroll_y,
        };

        let waiting_overlay = (!has_wave).then(|| {
            let (title, subtitle) = if !has_core {
                (
                    "Connect to a Board",
                    "Connect to an Alchitry board with debugging enabled above to capture waveforms. You can set triggers and radices on the left.",
                )
            } else if is_streaming_active {
                (
                    "Streaming Live…",
                    "Waiting for streamed samples from the FPGA, or click Stop above.",
                )
            } else if is_running {
                (
                    "Armed — Waiting for Trigger",
                    "Waiting for the trigger condition on the FPGA, or click Force Trigger or Cancel above.",
                )
            } else {
                (
                    "Ready to Capture",
                    "Configure trigger conditions or disable unused signals on the left to reclaim BRAM depth, then click Arm.",
                )
            };
            div()
                .id("dbg-waveform-empty-overlay")
                .test_support()
                .absolute()
                .top(px(DEBUGGER_RULER_HEIGHT_PX))
                .left_0()
                .right_0()
                .bottom_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.background.alpha(0.75))
                .p_4()
                .child(
                    div()
                        .max_w(px(360.))
                        .p_4()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1p5()
                        .child(div().text_sm().font_semibold().child(title))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(subtitle),
                        ),
                )
        });

        let waveform_pane = div()
            .id("dbg-capture-waveform-pane")
            .test_support()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(canvas_el)
            .children(waiting_overlay);

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(row1)
            .children(mismatch_banner)
            .children(clock_freq_warning)
            .child(row2)
            .child(
                div().flex_1().min_h_0().w_full().overflow_hidden().child(
                    h_resizable("dbg-capture-split")
                        .with_state(&self.capture_split_state)
                        .with_handle_appearance(sash_handle_appearance())
                        .child(
                            resizable_panel()
                                .size(px(470.0))
                                .size_range(px(340.0)..px(820.0))
                                .child(signal_list_pane),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(240.0)..Pixels::MAX)
                                .child(waveform_pane),
                        ),
                ),
            )
            .into_any_element()
    }
}

fn trigger_rule_badge(rule: TriggerRule) -> &'static str {
    match rule {
        TriggerRule::DontCare => "—",
        TriggerRule::Low => "0",
        TriggerRule::High => "1",
        TriggerRule::Rising => "↑",
        TriggerRule::Falling => "↓",
        TriggerRule::AnyEdge => "↕",
    }
}

fn multibit_trigger_summary(row: &state::SignalRowState) -> (String, String) {
    let active_count = row.active_trigger_count();
    if active_count == 0 {
        return (
            "—".to_owned(),
            "Expand bits to set per-bit hardware triggers".to_owned(),
        );
    }

    let mut details: Vec<String> = Vec::new();
    for (bit, &rule) in row.bit_triggers.iter().enumerate() {
        if rule != TriggerRule::DontCare {
            if details.len() < 6 {
                details.push(format!(
                    "{}[{bit}]={}",
                    row.lucid_path,
                    trigger_rule_badge(rule)
                ));
            } else {
                details.push("…".to_owned());
                break;
            }
        }
    }
    let tooltip = format!("{} — click to edit per-bit triggers", details.join(", "));

    // If every bit of a <=16-bit signal has a concrete 0/1 level match, display `=0x...`.
    if row.width <= 16
        && row.bit_triggers.len() == row.width as usize
        && row
            .bit_triggers
            .iter()
            .all(|&r| matches!(r, TriggerRule::Low | TriggerRule::High))
    {
        let mut val = 0u32;
        for (bit, &rule) in row.bit_triggers.iter().enumerate() {
            if rule == TriggerRule::High {
                val |= 1u32 << bit;
            }
        }
        let hex_digits = (row.width as usize).div_ceil(4);
        return (format!("=0x{val:0hex_digits$X}"), tooltip);
    }

    (format!("{active_count}b"), tooltip)
}

fn radix_badge(radix: ValueRadix) -> &'static str {
    match radix {
        ValueRadix::Hex => "Hex",
        ValueRadix::UnsignedDec | ValueRadix::SignedDec => "Dec",
        ValueRadix::Binary => "Bin",
        ValueRadix::Ascii => "ASCII",
        ValueRadix::Analog => "Dec",
        ValueRadix::Enum => "Enum",
    }
}
