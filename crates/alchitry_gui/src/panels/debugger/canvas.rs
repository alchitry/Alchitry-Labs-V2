//! Embedded interactive waveform canvas for the Hardware Debugger Capture view.
//!
//! Renders captured digital, bus, and analog traces aligned 1:1 with the
//! left-hand probed-signal, capture-mask, trigger, radix, and cursor-value rows.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use alchitry_waveform::{LoadedWaveform, ValueRadix, WaveSignal, format_time_ps};
use gpui_kit::{component::ActiveTheme, *};

use crate::{
    panels::simulation::{
        canvas::{
            EDGE_SNAP_THRESHOLD_PX, RULER_HEIGHT_PX, WaveformPalette, paint_ruler,
            paint_signal_row_with_palette, register_viewport_canvas_handlers, signal_color_palette,
            snap_to_nearest_edge,
        },
        state::WaveformViewport,
    },
    ui::waveform_graph::{
        DragPanInteraction, WaveformOverlaySpec, paint_delta_span_band,
        paint_overflow_gap_backgrounds, paint_time_ruler, paint_waveform_canvas_chrome,
        paint_waveform_overlays, paint_waveform_row_backdrop, pick_nice_step, shape_cached_label,
        visible_row_range,
    },
};

pub(crate) const DEBUGGER_RULER_HEIGHT_PX: f32 = RULER_HEIGHT_PX;
pub(crate) const DEBUGGER_ROW_HEIGHT_PX: f32 = 30.0;

pub(crate) type CanvasChangeCallback = Rc<dyn Fn(&mut App)>;
pub(crate) type CanvasRowSelectCallback = Rc<dyn Fn(usize, &mut App)>;
pub(crate) type CanvasScrollCallback = Rc<dyn Fn(f32, &mut App) -> bool>;

#[derive(Clone)]
pub(crate) struct DebuggerCanvasRow {
    pub(crate) signal: Option<Arc<WaveSignal>>,
    /// When `Some(bit)`, renders bit `bit` directly from the parent multi-bit
    /// `WaveSignal` without allocating or copying a separate bit-slice signal.
    pub(crate) bit_index: Option<u32>,
    pub(crate) radix: ValueRadix,
    pub(crate) signed: bool,
    pub(crate) enabled: bool,
    pub(crate) selected: bool,
    pub(crate) has_trigger: bool,
}

#[derive(Clone)]
pub(crate) struct DebuggerWaveformCanvas {
    pub(crate) id: ElementId,
    pub(crate) viewport: Rc<RefCell<WaveformViewport>>,
    pub(crate) wave: Option<Arc<LoadedWaveform>>,
    pub(crate) cycle_mode: bool,
    pub(crate) rows: Arc<Vec<DebuggerCanvasRow>>,
    pub(crate) scroll_y: f32,
    pub(crate) interaction: Rc<RefCell<DragPanInteraction>>,
    pub(crate) on_change: CanvasChangeCallback,
    pub(crate) on_user_pan: Option<CanvasChangeCallback>,
    pub(crate) on_select_row: CanvasRowSelectCallback,
    pub(crate) on_scroll_y: CanvasScrollCallback,
}

impl Element for DebuggerWaveformCanvas {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let width_px = f32::from(bounds.size.width);
        let height_px = f32::from(bounds.size.height);
        if width_px <= 2.0 || height_px <= DEBUGGER_RULER_HEIGHT_PX {
            return;
        }

        let viewport = self.viewport.borrow().time_window();
        let (theme, mono_font, ui_font) = {
            let t = cx.theme();
            (
                WaveformPalette::from_theme(t),
                font(t.mono_font_family.clone()),
                font(t.font_family.clone()),
            )
        };
        let (ruler_bounds, body_bounds) = paint_waveform_canvas_chrome(
            bounds,
            DEBUGGER_RULER_HEIGHT_PX,
            theme.background,
            theme.muted.alpha(0.35),
            theme.border,
            window,
        );

        // Time/cycle ruler (only tick-labeled when a capture is loaded)
        if self.wave.is_some() {
            window.with_content_mask(
                Some(ContentMask {
                    bounds: ruler_bounds,
                }),
                |window| {
                    if self.cycle_mode {
                        let step = pick_nice_step(viewport.visible_span_ps(), width_px, 95.0)
                            .round()
                            .max(1.0);
                        let allow_minor = step >= 2.0 && (step as u64).is_multiple_of(2);
                        paint_time_ruler(
                            ruler_bounds,
                            viewport.view_start_ps.max(0.0),
                            viewport.view_end_ps.max(0.0),
                            step,
                            DEBUGGER_RULER_HEIGHT_PX,
                            allow_minor,
                            &mono_font,
                            theme.muted_foreground,
                            theme.border,
                            |c| format!("{} cyc", c.round().max(0.0) as u64),
                            window,
                            cx,
                        );
                    } else {
                        paint_ruler(
                            ruler_bounds,
                            viewport,
                            &mono_font,
                            theme.muted_foreground,
                            theme.border,
                            window,
                            cx,
                        );
                    }
                },
            );
        }

        // Waveform rows clipped below the ruler
        window.with_content_mask(
            Some(ContentMask {
                bounds: body_bounds,
            }),
            |window| {
                let visible = visible_row_range(
                    self.scroll_y,
                    f32::from(body_bounds.size.height),
                    DEBUGGER_ROW_HEIGHT_PX,
                    self.rows.len(),
                );

                // 1. Row backgrounds & dividers
                for (row_idx, row) in self
                    .rows
                    .iter()
                    .enumerate()
                    .take(visible.end)
                    .skip(visible.start)
                {
                    let row_y = f32::from(body_bounds.origin.y)
                        + row_idx as f32 * DEBUGGER_ROW_HEIGHT_PX
                        - self.scroll_y;
                    let row_bounds = Bounds::new(
                        point(body_bounds.origin.x, px(row_y)),
                        size(body_bounds.size.width, px(DEBUGGER_ROW_HEIGHT_PX)),
                    );
                    paint_waveform_row_backdrop(
                        row_bounds,
                        row.selected,
                        row_idx,
                        theme.primary.alpha(0.10),
                        theme.muted.alpha(0.14),
                        Some(theme.border.alpha(0.35)),
                        window,
                    );
                }

                // 2. Delta span band between cursor A and ref cursor B
                if self.wave.is_some()
                    && let (Some(a), Some(b)) = (viewport.cursor_ps, viewport.ref_cursor_ps)
                {
                    paint_delta_span_band(
                        body_bounds,
                        viewport.time_to_x(a as f64, width_px),
                        viewport.time_to_x(b as f64, width_px),
                        theme.info.alpha(0.10),
                        window,
                    );
                }

                // 2b. Dropped overflow region background shading (behind signal traces)
                if let Some(wave) = &self.wave {
                    paint_overflow_gap_backgrounds(
                        body_bounds,
                        &wave.overflow_gaps,
                        |t| viewport.time_to_x(t, width_px),
                        theme.danger,
                        window,
                    );
                }

                // 3. Signal traces (or masked-off notice)
                if self.wave.is_some() {
                    for (row_idx, row) in self
                        .rows
                        .iter()
                        .enumerate()
                        .take(visible.end)
                        .skip(visible.start)
                    {
                        let row_y = f32::from(body_bounds.origin.y)
                            + row_idx as f32 * DEBUGGER_ROW_HEIGHT_PX
                            - self.scroll_y;
                        let row_bounds = Bounds::new(
                            point(body_bounds.origin.x, px(row_y)),
                            size(body_bounds.size.width, px(DEBUGGER_ROW_HEIGHT_PX)),
                        );

                        if !row.enabled || row.signal.is_none() {
                            let note = if !row.enabled {
                                "Masked off (BRAM reclaimed)"
                            } else {
                                "Not in last capture"
                            };
                            let shaped = shape_cached_label(
                                note,
                                px(11.0),
                                &ui_font,
                                theme.muted_foreground.alpha(0.55),
                                window,
                            );
                            let _ = shaped.paint(
                                point(
                                    body_bounds.origin.x + px(10.0),
                                    px(row_y + (DEBUGGER_ROW_HEIGHT_PX - 14.0) * 0.5),
                                ),
                                px(14.0),
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                            continue;
                        }

                        if let Some(signal) = &row.signal {
                            let color = if row.has_trigger
                                && (row.bit_index.is_some() || signal.bits <= 1)
                            {
                                theme.warning
                            } else {
                                signal_color_palette(signal, theme)
                            };
                            paint_signal_row_with_palette(
                                row_bounds,
                                signal,
                                row.bit_index,
                                row.radix,
                                row.signed,
                                None,
                                None,
                                viewport,
                                color,
                                &mono_font,
                                theme,
                                window,
                                cx,
                            );
                        }
                    }
                }
            },
        );

        // 4. Full-height overlays (overflow gap edges/badges, trigger marker, hover, ref cursor, primary cursor)
        if let Some(wave) = &self.wave {
            let cycle_mode = self.cycle_mode;
            paint_waveform_overlays(
                bounds,
                &WaveformOverlaySpec {
                    ruler_height_px: DEBUGGER_RULER_HEIGHT_PX,
                    overflow_gaps: &wave.overflow_gaps,
                    trigger_marker: wave.trigger_marker.as_ref(),
                    extra_marker: None,
                    hover_ps: viewport.hover_ps,
                    ref_cursor_ps: viewport.ref_cursor_ps,
                    cursor_ps: viewport.cursor_ps,
                    colors: theme.overlay_colors(),
                },
                &mono_font,
                |t| viewport.time_to_x(t, width_px),
                |t| {
                    if cycle_mode {
                        format!("{t} cyc")
                    } else {
                        format_time_ps(t)
                    }
                },
                window,
                cx,
            );

            self.register_mouse_handlers(bounds, hitbox, window);
        }
    }
}

impl DebuggerWaveformCanvas {
    fn register_mouse_handlers(
        &self,
        bounds: Bounds<Pixels>,
        hitbox: &Hitbox,
        window: &mut Window,
    ) {
        let viewport_for_mut = self.viewport.clone();
        let viewport_for_click = self.viewport.clone();
        let rows = self.rows.clone();
        let on_select_row = self.on_select_row.clone();
        let on_change = self.on_change.clone();

        register_viewport_canvas_handlers(
            bounds,
            hitbox,
            self.interaction.clone(),
            DEBUGGER_RULER_HEIGHT_PX,
            DEBUGGER_ROW_HEIGHT_PX,
            self.scroll_y,
            move |f| f(&mut viewport_for_mut.borrow_mut()),
            self.on_user_pan.clone(),
            Rc::new(move |click, cx| {
                let mut vp = viewport_for_click.borrow_mut();
                let mut clicked_ps = vp.x_to_time_ps(click.local_x, click.width_px);
                let mut selected_row = None;

                if let Some(idx) = click.row_idx
                    && let Some(row) = rows.get(idx)
                {
                    selected_row = Some(idx);
                    if row.enabled
                        && let Some(signal) = &row.signal
                    {
                        let tw = vp.time_window();
                        if let Some(snapped) = snap_to_nearest_edge(
                            signal,
                            row.bit_index,
                            tw,
                            click.local_x,
                            click.width_px,
                            EDGE_SNAP_THRESHOLD_PX,
                        ) {
                            clicked_ps = snapped;
                        }
                    }
                }

                if click.shift {
                    vp.ref_cursor_ps = Some(clicked_ps);
                } else {
                    vp.cursor_ps = Some(clicked_ps);
                }
                drop(vp);
                if let Some(idx) = selected_row {
                    on_select_row(idx, cx);
                }
                on_change(cx);
            }),
            self.on_scroll_y.clone(),
            self.on_change.clone(),
            window,
        );
    }
}
