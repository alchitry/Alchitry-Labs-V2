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
            RULER_HEIGHT_PX, WaveformPalette, paint_ruler, paint_signal_row_with_palette,
            signal_color_palette, snap_to_nearest_bit_edge, snap_to_nearest_edge,
        },
        state::WaveformViewport,
    },
    ui::waveform_graph::{
        DragPanInteraction, paint_time_ruler, paint_vertical_marker, pick_nice_step,
        shape_cached_label,
    },
};

pub(crate) const DEBUGGER_RULER_HEIGHT_PX: f32 = RULER_HEIGHT_PX;
pub(crate) const DEBUGGER_ROW_HEIGHT_PX: f32 = 30.0;

pub(crate) type CanvasChangeCallback = Rc<dyn Fn(&mut App)>;
pub(crate) type CanvasRowSelectCallback = Rc<dyn Fn(usize, &mut App)>;
pub(crate) type CanvasScrollCallback = Rc<dyn Fn(f32, &mut App)>;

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
        let ruler_bounds = Bounds::new(
            bounds.origin,
            size(bounds.size.width, px(DEBUGGER_RULER_HEIGHT_PX)),
        );
        let body_bounds = Bounds::new(
            point(
                bounds.origin.x,
                bounds.origin.y + px(DEBUGGER_RULER_HEIGHT_PX),
            ),
            size(
                bounds.size.width,
                px((height_px - DEBUGGER_RULER_HEIGHT_PX).max(0.0)),
            ),
        );

        // Background & ruler bar
        window.paint_quad(fill(bounds, theme.background));
        window.paint_quad(fill(ruler_bounds, theme.muted.alpha(0.35)));
        window.paint_quad(fill(
            Bounds::new(
                point(
                    bounds.origin.x,
                    bounds.origin.y + px(DEBUGGER_RULER_HEIGHT_PX - 1.0),
                ),
                size(bounds.size.width, px(1.0)),
            ),
            theme.border,
        ));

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
                let body_h = f32::from(body_bounds.size.height);
                let first_visible =
                    (self.scroll_y / DEBUGGER_ROW_HEIGHT_PX).floor().max(0.0) as usize;
                let visible_count = (body_h / DEBUGGER_ROW_HEIGHT_PX).ceil() as usize + 2;
                let last_visible = (first_visible + visible_count).min(self.rows.len());

                // 1. Row backgrounds & dividers
                for (row_idx, row) in self
                    .rows
                    .iter()
                    .enumerate()
                    .take(last_visible)
                    .skip(first_visible)
                {
                    let row_y = f32::from(body_bounds.origin.y)
                        + row_idx as f32 * DEBUGGER_ROW_HEIGHT_PX
                        - self.scroll_y;
                    let row_bounds = Bounds::new(
                        point(body_bounds.origin.x, px(row_y)),
                        size(body_bounds.size.width, px(DEBUGGER_ROW_HEIGHT_PX)),
                    );
                    if row.selected {
                        window.paint_quad(fill(row_bounds, theme.primary.alpha(0.10)));
                    } else if row_idx % 2 == 1 {
                        window.paint_quad(fill(row_bounds, theme.muted.alpha(0.14)));
                    }
                    window.paint_quad(fill(
                        Bounds::new(
                            point(
                                body_bounds.origin.x,
                                px(row_y + DEBUGGER_ROW_HEIGHT_PX - 1.0),
                            ),
                            size(body_bounds.size.width, px(1.0)),
                        ),
                        theme.border.alpha(0.35),
                    ));
                }

                // 2. Delta span band between cursor A and ref cursor B
                if self.wave.is_some()
                    && let (Some(a), Some(b)) = (viewport.cursor_ps, viewport.ref_cursor_ps)
                {
                    let x_a = viewport.time_to_x(a as f64, width_px);
                    let x_b = viewport.time_to_x(b as f64, width_px);
                    let left = x_a.min(x_b).clamp(0.0, width_px);
                    let right = x_a.max(x_b).clamp(0.0, width_px);
                    if right > left {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(body_bounds.origin.x + px(left), body_bounds.origin.y),
                                size(px(right - left), body_bounds.size.height),
                            ),
                            theme.info.alpha(0.10),
                        ));
                    }
                }

                // 3. Signal traces (or masked-off notice)
                if self.wave.is_some() {
                    for (row_idx, row) in self
                        .rows
                        .iter()
                        .enumerate()
                        .take(last_visible)
                        .skip(first_visible)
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

        // 4. Full-height overlays (overflow gaps, trigger marker, hover, ref cursor, primary cursor)
        if let Some(wave) = &self.wave {
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for gap in &wave.overflow_gaps {
                    let x0 = viewport
                        .time_to_x(gap.start_time_ps as f64, width_px)
                        .clamp(0.0, width_px);
                    let x1 = viewport
                        .time_to_x(gap.end_time_ps as f64, width_px)
                        .clamp(0.0, width_px);
                    if x1 > x0 {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(
                                    bounds.origin.x + px(x0),
                                    bounds.origin.y + px(DEBUGGER_RULER_HEIGHT_PX),
                                ),
                                size(
                                    px((x1 - x0).max(2.0)),
                                    px((height_px - DEBUGGER_RULER_HEIGHT_PX).max(0.0)),
                                ),
                            ),
                            theme.danger.alpha(0.14),
                        ));
                    }
                }

                if let Some(ref trig) = wave.trigger_marker {
                    let x = viewport.time_to_x(trig.time_ps as f64, width_px);
                    if x >= 0.0 && x <= width_px {
                        let label = trig.label.as_deref().unwrap_or("TRIG");
                        paint_vertical_marker(
                            bounds,
                            x,
                            theme.warning,
                            Some(label),
                            &mono_font,
                            theme.background,
                            window,
                            cx,
                        );
                    }
                }

                if let Some(hover_ps) = viewport.hover_ps {
                    let x = viewport.time_to_x(hover_ps as f64, width_px);
                    if x >= 0.0 && x <= width_px {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(
                                    bounds.origin.x + px(x),
                                    bounds.origin.y + px(DEBUGGER_RULER_HEIGHT_PX),
                                ),
                                size(px(1.0), px((height_px - DEBUGGER_RULER_HEIGHT_PX).max(0.0))),
                            ),
                            theme.foreground.alpha(0.22),
                        ));
                    }
                }

                if let Some(ref_ps) = viewport.ref_cursor_ps {
                    let x = viewport.time_to_x(ref_ps as f64, width_px);
                    if x >= 0.0 && x <= width_px {
                        let label = if self.cycle_mode {
                            format!("B {ref_ps} cyc")
                        } else {
                            format!("B {}", format_time_ps(ref_ps))
                        };
                        paint_vertical_marker(
                            bounds,
                            x,
                            theme.info,
                            Some(&label),
                            &mono_font,
                            theme.background,
                            window,
                            cx,
                        );
                    }
                }

                if let Some(cursor_ps) = viewport.cursor_ps {
                    let x = viewport.time_to_x(cursor_ps as f64, width_px);
                    if x >= 0.0 && x <= width_px {
                        let label = if self.cycle_mode {
                            format!("{cursor_ps} cyc")
                        } else {
                            format_time_ps(cursor_ps)
                        };
                        paint_vertical_marker(
                            bounds,
                            x,
                            theme.primary,
                            Some(&label),
                            &mono_font,
                            theme.background,
                            window,
                            cx,
                        );
                    }
                }
            });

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
        let width_px = f32::from(bounds.size.width);
        let scroll_y = self.scroll_y;

        // Scroll wheel: zoom around cursor, Shift/horizontal pans, Alt scrolls rows vertically.
        {
            let viewport = self.viewport.clone();
            let on_change = self.on_change.clone();
            let on_user_pan = self.on_user_pan.clone();
            let on_scroll_y = self.on_scroll_y.clone();
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                    return;
                }
                let delta = event.delta.pixel_delta(px(20.0));
                let dx = f32::from(delta.x);
                let dy = f32::from(delta.y);

                if event.modifiers.alt {
                    on_scroll_y(-dy, cx);
                    cx.stop_propagation();
                    return;
                }

                let local_x = (f32::from(event.position.x - bounds.origin.x)).clamp(0.0, width_px);
                let mut vp = viewport.borrow_mut();
                let mut panned = false;
                if event.modifiers.shift || dx.abs() > dy.abs() {
                    let pan_dx = if dx.abs() > dy.abs() { dx } else { dy };
                    vp.pan_by_pixels(pan_dx, width_px);
                    panned = true;
                } else if dy.abs() > 0.01 {
                    let anchor = f64::from(local_x / width_px.max(1.0));
                    let factor = if dy > 0.0 { 0.82 } else { 1.22 };
                    vp.zoom_around(anchor, factor);
                }
                drop(vp);
                if panned && let Some(cb) = &on_user_pan {
                    cb(cx);
                }
                on_change(cx);
                cx.stop_propagation();
            });
        }

        // Mouse down: double-click fits duration, single-click starts drag/cursor placement.
        {
            let viewport = self.viewport.clone();
            let interaction = self.interaction.clone();
            let on_change = self.on_change.clone();
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Left
                    || !hitbox.is_hovered(window)
                {
                    return;
                }
                if event.click_count >= 2 {
                    viewport.borrow_mut().fit_to_duration();
                    on_change(cx);
                    cx.stop_propagation();
                    return;
                }
                let local_x = f32::from(event.position.x - bounds.origin.x);
                interaction.borrow_mut().begin(local_x);
                cx.stop_propagation();
            });
        }

        // Mouse move: pan while dragging, or update hover crosshair.
        {
            let viewport = self.viewport.clone();
            let interaction = self.interaction.clone();
            let on_change = self.on_change.clone();
            let on_user_pan = self.on_user_pan.clone();
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let local_x = f32::from(event.position.x - bounds.origin.x);
                if interaction.borrow().is_dragging() {
                    if let Some(dx) = interaction.borrow_mut().update(local_x) {
                        viewport.borrow_mut().pan_by_pixels(dx, width_px);
                        if let Some(cb) = &on_user_pan {
                            cb(cx);
                        }
                        on_change(cx);
                    }
                    return;
                }

                if hitbox.is_hovered(window) {
                    let clamped_x = local_x.clamp(0.0, width_px);
                    let mut vp = viewport.borrow_mut();
                    let hover_ps = vp.x_to_time_ps(clamped_x, width_px);
                    if vp.hover_ps != Some(hover_ps) {
                        vp.hover_ps = Some(hover_ps);
                        drop(vp);
                        on_change(cx);
                    }
                } else {
                    let mut vp = viewport.borrow_mut();
                    if vp.hover_ps.is_some() {
                        vp.hover_ps = None;
                        drop(vp);
                        on_change(cx);
                    }
                }
            });
        }

        // Mouse up: commit click cursor (with soft edge snap!) or end drag pan.
        {
            let viewport = self.viewport.clone();
            let rows = self.rows.clone();
            let interaction = self.interaction.clone();
            let on_change = self.on_change.clone();
            let on_select_row = self.on_select_row.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                    return;
                }
                let Some(was_drag) = interaction.borrow_mut().end() else {
                    return;
                };
                if was_drag {
                    return;
                }

                let local_x = (f32::from(event.position.x - bounds.origin.x)).clamp(0.0, width_px);
                let local_y = f32::from(event.position.y - bounds.origin.y);
                let mut vp = viewport.borrow_mut();
                let mut clicked_ps = vp.x_to_time_ps(local_x, width_px);
                let mut selected_row = None;

                if local_y >= DEBUGGER_RULER_HEIGHT_PX {
                    let row_idx = ((local_y - DEBUGGER_RULER_HEIGHT_PX + scroll_y)
                        / DEBUGGER_ROW_HEIGHT_PX)
                        .floor();
                    if row_idx >= 0.0
                        && let Some(row) = rows.get(row_idx as usize)
                    {
                        selected_row = Some(row_idx as usize);
                        if row.enabled
                            && let Some(signal) = &row.signal
                        {
                            let tw = vp.time_window();
                            let snapped = match row.bit_index {
                                Some(bit) => snap_to_nearest_bit_edge(
                                    signal, bit, tw, local_x, width_px, 7.0,
                                ),
                                None => snap_to_nearest_edge(signal, tw, local_x, width_px, 7.0),
                            };
                            if let Some(snapped) = snapped {
                                clicked_ps = snapped;
                            }
                        }
                    }
                }

                if event.modifiers.shift {
                    vp.ref_cursor_ps = Some(clicked_ps);
                } else {
                    vp.cursor_ps = Some(clicked_ps);
                }
                drop(vp);
                if let Some(idx) = selected_row {
                    on_select_row(idx, cx);
                }
                on_change(cx);
            });
        }
    }
}
