use std::{cell::RefCell, rc::Rc, sync::Arc};

use alchitry_waveform::{
    BitState, EnumStateTable, LoadedWaveform, SignalRole, SignalValueKind, Transition, ValueRadix,
    WaveSignal, format_time_ps,
};
use gpui_kit::{component::ActiveTheme, *};

use crate::ui::waveform_graph::{
    DragPanInteraction, paint_analog_step_segments, paint_time_ruler, paint_vertical_marker,
    pick_tick_step_ps,
};

use super::state::{SimulationModel, VisibleRow, WaveformViewport};

pub(crate) const RULER_HEIGHT_PX: f32 = 28.0;
pub(crate) const ROW_HEIGHT_PX: f32 = 26.0;

pub(crate) type CanvasInteractionState = DragPanInteraction;

pub(crate) type CanvasChangeCallback = Rc<dyn Fn(&mut App)>;
pub(crate) type CanvasScrollCallback = Rc<dyn Fn(f32, &mut App)>;

#[derive(Clone)]
pub(crate) struct WaveformCanvas {
    pub(crate) id: ElementId,
    pub(crate) simulation: Rc<RefCell<SimulationModel>>,
    pub(crate) wave: Arc<LoadedWaveform>,
    pub(crate) rows: Arc<Vec<VisibleRow>>,
    pub(crate) scroll_y: f32,
    pub(crate) failure_time_ps: Option<u64>,
    pub(crate) interaction: Rc<RefCell<CanvasInteractionState>>,
    pub(crate) on_change: CanvasChangeCallback,
    pub(crate) on_scroll_y: CanvasScrollCallback,
}

impl Element for WaveformCanvas {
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
        if width_px <= 2.0 || height_px <= RULER_HEIGHT_PX {
            return;
        }

        let viewport = self.simulation.borrow().viewport.clone();
        let theme = cx.theme().clone();
        let mono_font = font(theme.mono_font_family.clone());
        let ruler_bounds = Bounds::new(bounds.origin, size(bounds.size.width, px(RULER_HEIGHT_PX)));
        let body_bounds = Bounds::new(
            point(bounds.origin.x, bounds.origin.y + px(RULER_HEIGHT_PX)),
            size(
                bounds.size.width,
                px((height_px - RULER_HEIGHT_PX).max(0.0)),
            ),
        );

        // Background
        window.paint_quad(fill(bounds, theme.background));
        window.paint_quad(fill(ruler_bounds, theme.muted.alpha(0.35)));
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.origin.x, bounds.origin.y + px(RULER_HEIGHT_PX - 1.0)),
                size(bounds.size.width, px(1.0)),
            ),
            theme.border,
        ));

        // Paint ruler ticks & labels
        window.with_content_mask(
            Some(ContentMask {
                bounds: ruler_bounds,
            }),
            |window| {
                paint_ruler(
                    ruler_bounds,
                    &viewport,
                    &mono_font,
                    theme.muted_foreground,
                    theme.border,
                    window,
                    cx,
                );
            },
        );

        // Paint body rows & waveforms clipped cleanly below ruler
        window.with_content_mask(
            Some(ContentMask {
                bounds: body_bounds,
            }),
            |window| {
                let body_h = f32::from(body_bounds.size.height);
                let first_visible = (self.scroll_y / ROW_HEIGHT_PX).floor().max(0.0) as usize;
                let visible_count = (body_h / ROW_HEIGHT_PX).ceil() as usize + 2;
                let last_visible = (first_visible + visible_count).min(self.rows.len());

                // 1. Row zebra striping & selected row highlight
                for (row_idx, row) in self
                    .rows
                    .iter()
                    .enumerate()
                    .take(last_visible)
                    .skip(first_visible)
                {
                    let row_y = f32::from(body_bounds.origin.y) + row_idx as f32 * ROW_HEIGHT_PX
                        - self.scroll_y;
                    let row_bounds = Bounds::new(
                        point(body_bounds.origin.x, px(row_y)),
                        size(body_bounds.size.width, px(ROW_HEIGHT_PX)),
                    );
                    match row {
                        VisibleRow::GroupHeader { .. } => {
                            window.paint_quad(fill(row_bounds, theme.muted.alpha(0.32)));
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(body_bounds.origin.x, px(row_y + ROW_HEIGHT_PX - 1.0)),
                                    size(body_bounds.size.width, px(1.0)),
                                ),
                                theme.border.alpha(0.45),
                            ));
                        }
                        VisibleRow::Signal { signal, .. } => {
                            let is_selected =
                                viewport.selected_signal_id.as_deref() == Some(signal.id.as_str());
                            if is_selected {
                                window.paint_quad(fill(row_bounds, theme.primary.alpha(0.10)));
                            } else if row_idx % 2 == 1 {
                                window.paint_quad(fill(row_bounds, theme.muted.alpha(0.16)));
                            }
                        }
                    }
                }

                // 2. Subtle clock rising-edge vertical gridlines
                paint_clock_gridlines(
                    body_bounds,
                    &viewport,
                    &self.wave.clock_rising_edges_ps,
                    theme.border.alpha(0.28),
                    window,
                );

                // 3. Delta span band between cursor A and ref cursor B
                if let (Some(a), Some(b)) = (viewport.cursor_ps, viewport.ref_cursor_ps) {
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

                // 4. Signal traces
                for (row_idx, row) in self
                    .rows
                    .iter()
                    .enumerate()
                    .take(last_visible)
                    .skip(first_visible)
                {
                    let VisibleRow::Signal {
                        signal,
                        radix,
                        enum_table,
                        ..
                    } = row
                    else {
                        continue;
                    };
                    let row_y = f32::from(body_bounds.origin.y) + row_idx as f32 * ROW_HEIGHT_PX
                        - self.scroll_y;
                    let row_bounds = Bounds::new(
                        point(body_bounds.origin.x, px(row_y)),
                        size(body_bounds.size.width, px(ROW_HEIGHT_PX)),
                    );
                    let base_color = signal_color(signal, &theme);
                    let stroke_color = if signal.is_static && !signal.is_clock {
                        base_color.alpha(0.58)
                    } else {
                        base_color
                    };
                    paint_signal_row(
                        row_bounds,
                        signal,
                        *radix,
                        enum_table.as_deref(),
                        &viewport,
                        stroke_color,
                        &mono_font,
                        &theme,
                        window,
                        cx,
                    );
                }
            },
        );

        // 5. Full-height overlays (overflow gaps, trigger marker, failure marker, hover crosshair, ref cursor B, primary cursor A)
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for gap in &self.wave.overflow_gaps {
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
                                bounds.origin.y + px(RULER_HEIGHT_PX),
                            ),
                            size(
                                px((x1 - x0).max(2.0)),
                                px((height_px - RULER_HEIGHT_PX).max(0.0)),
                            ),
                        ),
                        theme.danger.alpha(0.14),
                    ));
                }
            }

            if let Some(ref trig) = self.wave.trigger_marker {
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

            if let Some(fail_ps) = self.failure_time_ps
                && fail_ps > 0
            {
                let x = viewport.time_to_x(fail_ps as f64, width_px);
                if x >= 0.0 && x <= width_px {
                    paint_vertical_marker(
                        bounds,
                        x,
                        theme.danger,
                        Some("FAIL"),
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
                                bounds.origin.y + px(RULER_HEIGHT_PX),
                            ),
                            size(px(1.0), px((height_px - RULER_HEIGHT_PX).max(0.0))),
                        ),
                        theme.foreground.alpha(0.22),
                    ));
                }
            }

            if let Some(ref_ps) = viewport.ref_cursor_ps {
                let x = viewport.time_to_x(ref_ps as f64, width_px);
                if x >= 0.0 && x <= width_px {
                    let label = format!("B {}", format_time_ps(ref_ps));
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
                    let label = format_time_ps(cursor_ps);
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

        // 6. Mouse interaction listeners
        self.register_mouse_handlers(bounds, hitbox, window);
    }
}

impl WaveformCanvas {
    fn register_mouse_handlers(
        &self,
        bounds: Bounds<Pixels>,
        hitbox: &Hitbox,
        window: &mut Window,
    ) {
        let width_px = f32::from(bounds.size.width);
        let scroll_y = self.scroll_y;

        // Scroll wheel: zoom centered on cursor, Shift+wheel pans horizontally, Ctrl/Alt or
        // plain vertical scroll over signals if needed (we zoom on wheel, pan on Shift/horizontal).
        {
            let sim = self.simulation.clone();
            let on_change = self.on_change.clone();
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
                    // Alt+wheel scrolls signal list vertically while hovering waveform.
                    on_scroll_y(-dy, cx);
                    cx.stop_propagation();
                    return;
                }

                let local_x = (f32::from(event.position.x - bounds.origin.x)).clamp(0.0, width_px);
                let mut model = sim.borrow_mut();
                if event.modifiers.shift || dx.abs() > dy.abs() {
                    let pan_dx = if dx.abs() > dy.abs() { dx } else { dy };
                    model.viewport.pan_by_pixels(pan_dx, width_px);
                } else if dy.abs() > 0.01 {
                    let anchor = f64::from(local_x / width_px.max(1.0));
                    let factor = if dy > 0.0 { 0.82 } else { 1.22 };
                    model.viewport.zoom_around(anchor, factor);
                }
                drop(model);
                on_change(cx);
                cx.stop_propagation();
            });
        }

        // Mouse down: double-click fits duration, single-click begins drag/cursor placement.
        {
            let sim = self.simulation.clone();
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
                    sim.borrow_mut().viewport.fit_to_duration();
                    on_change(cx);
                    cx.stop_propagation();
                    return;
                }
                let local_x = f32::from(event.position.x - bounds.origin.x);
                interaction.borrow_mut().begin(local_x);
                cx.stop_propagation();
            });
        }

        // Mouse move: update live hover timestamp or pan if dragging.
        {
            let sim = self.simulation.clone();
            let interaction = self.interaction.clone();
            let on_change = self.on_change.clone();
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let local_x = f32::from(event.position.x - bounds.origin.x);
                if interaction.borrow().is_dragging() {
                    let dx = interaction.borrow_mut().update(local_x);
                    if let Some(dx) = dx {
                        sim.borrow_mut().viewport.pan_by_pixels(dx, width_px);
                        on_change(cx);
                    }
                    return;
                }

                if hitbox.is_hovered(window) {
                    let clamped_x = local_x.clamp(0.0, width_px);
                    let mut model = sim.borrow_mut();
                    let hover_ps = model.viewport.x_to_time_ps(clamped_x, width_px);
                    if model.viewport.hover_ps != Some(hover_ps) {
                        model.viewport.hover_ps = Some(hover_ps);
                        drop(model);
                        on_change(cx);
                    }
                } else {
                    let mut model = sim.borrow_mut();
                    if model.viewport.hover_ps.is_some() {
                        model.viewport.hover_ps = None;
                        drop(model);
                        on_change(cx);
                    }
                }
            });
        }

        // Mouse up: commit click cursor (with soft edge snap!) or end drag pan.
        {
            let sim = self.simulation.clone();
            let rows = self.rows.clone();
            let interaction = self.interaction.clone();
            let on_change = self.on_change.clone();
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
                let mut model = sim.borrow_mut();
                let mut clicked_ps = model.viewport.x_to_time_ps(local_x, width_px);

                // Select hovered signal row and soft-snap to nearest edge within 7 px.
                if local_y >= RULER_HEIGHT_PX {
                    let row_idx = ((local_y - RULER_HEIGHT_PX + scroll_y) / ROW_HEIGHT_PX).floor();
                    if row_idx >= 0.0
                        && let Some(VisibleRow::Signal { signal, .. }) = rows.get(row_idx as usize)
                    {
                        model.viewport.selected_signal_id = Some(signal.id.clone());
                        if let Some(snapped) =
                            snap_to_nearest_edge(signal, &model.viewport, local_x, width_px, 7.0)
                        {
                            clicked_ps = snapped;
                        }
                    }
                }

                if event.modifiers.shift {
                    model.viewport.ref_cursor_ps = Some(clicked_ps);
                } else {
                    model.viewport.cursor_ps = Some(clicked_ps);
                }
                drop(model);
                on_change(cx);
            });
        }
    }
}

pub(crate) fn snap_to_nearest_edge(
    signal: &WaveSignal,
    viewport: &WaveformViewport,
    click_x: f32,
    width_px: f32,
    threshold_px: f32,
) -> Option<u64> {
    let raw_ps = viewport.x_to_time_ps(click_x, width_px);
    let idx = signal
        .transitions
        .partition_point(|transition| transition.time_ps < raw_ps);
    let mut best: Option<(f32, u64)> = None;
    for candidate_idx in [idx.checked_sub(1), Some(idx)].into_iter().flatten() {
        if let Some(t) = signal.transitions.get(candidate_idx) {
            let x = viewport.time_to_x(t.time_ps as f64, width_px);
            let dist = (x - click_x).abs();
            if dist <= threshold_px && best.is_none_or(|(best_dist, _)| dist < best_dist) {
                best = Some((dist, t.time_ps));
            }
        }
    }
    best.map(|(_, t)| t)
}

pub(crate) fn signal_color(signal: &WaveSignal, theme: &gpui_kit::component::Theme) -> Hsla {
    match signal.role {
        SignalRole::Clock => theme.muted_foreground.alpha(0.75),
        SignalRole::Input => theme.info,
        SignalRole::Output => theme.primary,
        SignalRole::InOut => rgb(0xb87be8).into(),
        SignalRole::Internal => theme.success.alpha(0.85),
    }
}

pub(crate) fn paint_ruler(
    bounds: Bounds<Pixels>,
    viewport: &WaveformViewport,
    mono_font: &Font,
    text_color: Hsla,
    tick_color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let width_px = f32::from(bounds.size.width);
    let step_ps = pick_tick_step_ps(viewport.visible_span_ps(), width_px);
    paint_time_ruler(
        bounds,
        viewport.view_start_ps.max(0.0),
        viewport.view_end_ps.max(0.0),
        step_ps as f64,
        RULER_HEIGHT_PX,
        step_ps >= 2,
        mono_font,
        text_color,
        tick_color,
        |t| format_time_ps(t.round().max(0.0) as u64),
        window,
        cx,
    );
}

fn paint_clock_gridlines(
    body_bounds: Bounds<Pixels>,
    viewport: &WaveformViewport,
    rising_edges_ps: &[u64],
    color: Hsla,
    window: &mut Window,
) {
    if rising_edges_ps.len() < 2 {
        return;
    }
    let width_px = f32::from(body_bounds.size.width);
    let start_ps = viewport.view_start_ps.max(0.0) as u64;
    let end_ps = viewport.view_end_ps.ceil().max(0.0) as u64;
    let first = rising_edges_ps.partition_point(|&t| t < start_ps);
    let last = rising_edges_ps.partition_point(|&t| t <= end_ps);
    if last <= first {
        return;
    }
    // Only paint clock gridlines if average spacing is at least 12 px so it stays airy and readable.
    let count = last - first;
    if count as f32 * 12.0 > width_px {
        return;
    }
    for &edge_ps in &rising_edges_ps[first..last] {
        let x = viewport.time_to_x(edge_ps as f64, width_px);
        if x >= 0.0 && x <= width_px {
            window.paint_quad(fill(
                Bounds::new(
                    point(body_bounds.origin.x + px(x), body_bounds.origin.y),
                    size(px(1.0), body_bounds.size.height),
                ),
                color,
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_signal_row(
    row_bounds: Bounds<Pixels>,
    signal: &WaveSignal,
    radix: ValueRadix,
    enum_table: Option<&EnumStateTable>,
    viewport: &WaveformViewport,
    color: Hsla,
    mono_font: &Font,
    theme: &gpui_kit::component::Theme,
    window: &mut Window,
    cx: &mut App,
) {
    if signal.transitions.is_empty() {
        return;
    }

    let width_px = f32::from(row_bounds.size.width);
    let start_ps = viewport.view_start_ps.max(0.0) as u64;
    let end_ps = viewport
        .view_end_ps
        .ceil()
        .clamp(0.0, viewport.duration_ps as f64) as u64;

    // Find the first transition active at or before `view_start_ps`.
    let first_after_start = signal
        .transitions
        .partition_point(|t| t.time_ps <= start_ps);
    let start_idx = first_after_start.saturating_sub(1);
    let end_idx = signal
        .transitions
        .partition_point(|t| t.time_ps <= end_ps)
        .min(signal.transitions.len());

    if start_idx >= signal.transitions.len() {
        return;
    }
    let slice = &signal.transitions[start_idx..end_idx.max(start_idx + 1)];

    let render_as_enum_bus = radix == ValueRadix::Enum && enum_table.is_some();
    if signal.bits <= 1 && !render_as_enum_bus {
        paint_single_bit_trace(
            row_bounds,
            slice,
            signal.is_clock,
            viewport,
            color,
            theme,
            window,
        );
    } else if radix == ValueRadix::Analog {
        paint_analog_trace(row_bounds, signal, slice, viewport, color, theme, window);
    } else {
        paint_bus_trace(
            row_bounds, signal, slice, radix, enum_table, viewport, color, mono_font, theme,
            window, cx,
        );
    }
    let _ = width_px;
}

fn segment_x_span(
    slice: &[Transition],
    idx: usize,
    viewport: &WaveformViewport,
    width_px: f32,
) -> (f32, f32) {
    let t0 = slice[idx].time_ps as f64;
    let t1 = slice
        .get(idx + 1)
        .map(|next| next.time_ps as f64)
        .unwrap_or(viewport.duration_ps as f64);
    let x0 = viewport.time_to_x(t0, width_px).clamp(0.0, width_px);
    let x1 = viewport.time_to_x(t1, width_px).clamp(0.0, width_px);
    (x0, x1)
}

fn paint_single_bit_trace(
    row_bounds: Bounds<Pixels>,
    slice: &[Transition],
    is_clock: bool,
    viewport: &WaveformViewport,
    color: Hsla,
    theme: &gpui_kit::component::Theme,
    window: &mut Window,
) {
    let origin_x = f32::from(row_bounds.origin.x);
    let origin_y = f32::from(row_bounds.origin.y);
    let width_px = f32::from(row_bounds.size.width);
    let row_h = f32::from(row_bounds.size.height);
    let y_hi = origin_y + 5.0;
    let y_lo = origin_y + row_h - 5.0;
    let y_mid = (y_hi + y_lo) * 0.5;

    let mut stroke = PathBuilder::stroke(px(if is_clock { 1.1 } else { 1.5 }));
    let mut has_stroke = false;
    let mut prev_y: Option<f32> = None;

    let mut i = 0usize;
    while i < slice.len() {
        let (x0, mut x1) = segment_x_span(slice, i, viewport, width_px);
        let seg_w = x1 - x0;

        // Collapse ultra-dense or sub-pixel transitions (< 2px per segment,
        // including short UART/pin pulses in multi-second captures) into a
        // guaranteed-visible activity marker/band so pin changes never vanish.
        if seg_w < 2.0 && (i + 1 < slice.len() || (i > 0 && seg_w > 0.0)) {
            let band_start = x0;
            let mut band_end = x1;
            let mut j = i + 1;
            while j < slice.len() {
                let (nx0, nx1) = segment_x_span(slice, j, viewport, width_px);
                if nx1 - nx0 >= 2.5 {
                    break;
                }
                band_end = band_end.max(nx1);
                j += 1;
            }
            let raw_w = (band_end - band_start).max(0.0);
            let draw_w = raw_w.max(2.0).min(width_px);
            let draw_x = band_start.min((width_px - draw_w).max(0.0));
            let alpha = if is_clock {
                0.16
            } else if raw_w < 3.0 {
                0.65
            } else {
                0.30
            };
            window.paint_quad(fill(
                Bounds::new(
                    point(px(origin_x + draw_x), px(y_hi)),
                    size(px(draw_w), px(y_lo - y_hi)),
                ),
                color.alpha(alpha),
            ));
            prev_y = None;
            i = j;
            continue;
        }
        if x1 <= x0 {
            i += 1;
            continue;
        }

        let bit = match &slice[i].value {
            SignalValueKind::Bit(b) => *b,
            SignalValueKind::Bits(s) => BitState::from_char(s.chars().last().unwrap_or('x')),
            _ => BitState::X,
        };
        x1 = x1.max(x0);

        match bit {
            BitState::Zero => {
                if let Some(py) = prev_y {
                    stroke.line_to(point(px(origin_x + x0), px(y_lo)));
                    let _ = py;
                } else {
                    stroke.move_to(point(px(origin_x + x0), px(y_lo)));
                }
                stroke.line_to(point(px(origin_x + x1), px(y_lo)));
                has_stroke = true;
                prev_y = Some(y_lo);
            }
            BitState::One => {
                if !is_clock {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(origin_x + x0), px(y_hi)),
                            size(px(x1 - x0), px(y_lo - y_hi)),
                        ),
                        color.alpha(0.13),
                    ));
                }
                if prev_y.is_some() {
                    stroke.line_to(point(px(origin_x + x0), px(y_hi)));
                } else {
                    stroke.move_to(point(px(origin_x + x0), px(y_hi)));
                }
                stroke.line_to(point(px(origin_x + x1), px(y_hi)));
                has_stroke = true;
                prev_y = Some(y_hi);
            }
            BitState::X => {
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(origin_x + x0), px(y_hi)),
                        size(px(x1 - x0), px(y_lo - y_hi)),
                    ),
                    theme.danger.alpha(0.28),
                ));
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(origin_x + x0), px(y_mid)),
                        size(px(x1 - x0), px(1.2)),
                    ),
                    theme.danger,
                ));
                prev_y = None;
            }
            BitState::Z => {
                // Dashed centerline for high-Z
                let mut dash_x = x0;
                while dash_x < x1 {
                    let dash_w = (x1 - dash_x).min(5.0);
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(origin_x + dash_x), px(y_mid)),
                            size(px(dash_w), px(1.2)),
                        ),
                        theme.warning.alpha(0.75),
                    ));
                    dash_x += 8.0;
                }
                prev_y = None;
            }
        }
        i += 1;
    }

    if has_stroke && let Ok(path) = stroke.build() {
        window.paint_path(path, color);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_bus_trace(
    row_bounds: Bounds<Pixels>,
    signal: &WaveSignal,
    slice: &[Transition],
    radix: ValueRadix,
    enum_table: Option<&EnumStateTable>,
    viewport: &WaveformViewport,
    color: Hsla,
    mono_font: &Font,
    theme: &gpui_kit::component::Theme,
    window: &mut Window,
    cx: &mut App,
) {
    let origin_x = f32::from(row_bounds.origin.x);
    let origin_y = f32::from(row_bounds.origin.y);
    let width_px = f32::from(row_bounds.size.width);
    let row_h = f32::from(row_bounds.size.height);
    let y_top = origin_y + 4.0;
    let y_bot = origin_y + row_h - 4.0;
    let y_mid = (y_top + y_bot) * 0.5;

    let mut i = 0usize;
    while i < slice.len() {
        let (x0, x1) = segment_x_span(slice, i, viewport, width_px);
        let seg_w = x1 - x0;

        // Coalesce ultra-dense or sub-pixel bus transitions (< 4.5 px, including
        // zero-pixel bursts in multi-second traces) into a visible activity band.
        if seg_w < 4.5 && (i + 1 < slice.len() || (i > 0 && seg_w > 0.0)) {
            let band_start = x0;
            let mut band_end = x1;
            let mut any_x = slice[i].value.has_x();
            let mut j = i + 1;
            while j < slice.len() {
                let (nx0, nx1) = segment_x_span(slice, j, viewport, width_px);
                if nx1 - nx0 >= 5.0 {
                    break;
                }
                any_x |= slice[j].value.has_x();
                band_end = band_end.max(nx1);
                j += 1;
            }
            let raw_w = (band_end - band_start).max(0.0);
            let draw_w = raw_w.max(2.0).min(width_px);
            let draw_x = band_start.min((width_px - draw_w).max(0.0));
            let band_color = if any_x { theme.danger } else { color };
            let alpha = if raw_w < 3.0 { 0.65 } else { 0.28 };
            window.paint_quad(fill(
                Bounds::new(
                    point(px(origin_x + draw_x), px(y_top)),
                    size(px(draw_w), px(y_bot - y_top)),
                ),
                band_color.alpha(alpha),
            ));
            i = j;
            continue;
        }
        if seg_w <= 0.1 {
            i += 1;
            continue;
        }

        let value = &slice[i].value;
        if value.is_all_z() {
            let mut dash_x = x0;
            while dash_x < x1 {
                let dash_w = (x1 - dash_x).min(5.0);
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(origin_x + dash_x), px(y_mid)),
                        size(px(dash_w), px(1.25)),
                    ),
                    theme.warning.alpha(0.8),
                ));
                dash_x += 8.0;
            }
            i += 1;
            continue;
        }

        let has_x = value.has_x();
        let is_decoded_enum = radix == ValueRadix::Enum
            && enum_table.is_some_and(|table| table.decode_value(value).is_some());
        let seg_color = if has_x { theme.danger } else { color };
        let slope = 4.0_f32.min(seg_w * 0.35);
        let left_x = origin_x + x0;
        let right_x = origin_x + x1;

        // Filled hexagonal bus capsule
        let mut fill_path = PathBuilder::fill();
        fill_path.move_to(point(px(left_x), px(y_mid)));
        fill_path.line_to(point(px(left_x + slope), px(y_top)));
        fill_path.line_to(point(px(right_x - slope), px(y_top)));
        fill_path.line_to(point(px(right_x), px(y_mid)));
        fill_path.line_to(point(px(right_x - slope), px(y_bot)));
        fill_path.line_to(point(px(left_x + slope), px(y_bot)));
        fill_path.close();
        if let Ok(path) = fill_path.build() {
            let fill_alpha = if has_x {
                0.22
            } else if is_decoded_enum {
                0.16
            } else {
                0.10
            };
            window.paint_path(path, seg_color.alpha(fill_alpha));
        }

        // Crisp hexagonal outline
        let mut outline = PathBuilder::stroke(px(1.2));
        outline.move_to(point(px(left_x), px(y_mid)));
        outline.line_to(point(px(left_x + slope), px(y_top)));
        outline.line_to(point(px(right_x - slope), px(y_top)));
        outline.line_to(point(px(right_x), px(y_mid)));
        outline.line_to(point(px(right_x - slope), px(y_bot)));
        outline.line_to(point(px(left_x + slope), px(y_bot)));
        outline.line_to(point(px(left_x), px(y_mid)));
        if let Ok(path) = outline.build() {
            window.paint_path(path, seg_color.alpha(0.88));
        }

        // Value label inside capsule when there's comfortable breathing room
        let inner_w = seg_w - slope * 2.0 - 6.0;
        if inner_w >= 18.0 {
            let raw_text = value.format_with_enum(radix, signal.signed, enum_table);
            let label = elide_monospace(&raw_text, inner_w, 6.8);
            if !label.is_empty() {
                let text_color = if has_x {
                    theme.danger
                } else {
                    theme.foreground.alpha(0.92)
                };
                let shared = SharedString::from(label);
                let run = TextRun {
                    len: shared.len(),
                    font: mono_font.clone(),
                    color: text_color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped = window
                    .text_system()
                    .shape_line(shared, px(11.5), &[run], None);
                let text_w = f32::from(shaped.width());
                if text_w <= inner_w + 2.0 {
                    let center_x = left_x + slope + 3.0 + (inner_w - text_w) * 0.5;
                    let text_y = origin_y + (row_h - 14.0) * 0.5;
                    let _ = shaped.paint(
                        point(px(center_x), px(text_y)),
                        px(14.0),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            }
        }

        i += 1;
    }
}

fn paint_analog_trace(
    row_bounds: Bounds<Pixels>,
    signal: &WaveSignal,
    slice: &[Transition],
    viewport: &WaveformViewport,
    color: Hsla,
    theme: &gpui_kit::component::Theme,
    window: &mut Window,
) {
    let origin_x = f32::from(row_bounds.origin.x);
    let origin_y = f32::from(row_bounds.origin.y);
    let width_px = f32::from(row_bounds.size.width);
    let row_h = f32::from(row_bounds.size.height);
    let y_top = origin_y + 4.0;
    let y_bot = origin_y + row_h - 4.0;
    let (min_v, max_v) = signal.numeric_range().unwrap_or((0.0, 1.0));
    let segments = slice.iter().enumerate().map(|(i, transition)| {
        let (x0, x1) = segment_x_span(slice, i, viewport, width_px);
        (x0, x1, transition.value.to_f64(signal.signed))
    });
    paint_analog_step_segments(
        origin_x,
        y_top,
        y_bot,
        min_v,
        max_v,
        segments,
        color,
        theme.danger,
        window,
    );
}

fn elide_monospace(text: &str, max_width_px: f32, char_width_px: f32) -> String {
    let max_chars = (max_width_px / char_width_px).floor() as usize;
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 2 {
        return String::new();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::elide_monospace;

    #[test]
    fn elides_narrow_bus_labels_cleanly() {
        assert_eq!(elide_monospace("0x5A", 40.0, 7.0), "0x5A");
        assert_eq!(elide_monospace("0xDEADBEEF", 36.0, 7.0), "0xDE…");
        assert_eq!(elide_monospace("0xDEADBEEF", 10.0, 7.0), "");
    }
}
