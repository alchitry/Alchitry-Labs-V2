use std::{
    borrow::Cow,
    cell::RefCell,
    collections::HashMap,
    hash::{Hash, Hasher},
    rc::Rc,
    sync::{Arc, Weak},
};

use alchitry_waveform::{
    BitState, EnumStateTable, LoadedWaveform, SignalRole, SignalValueKind, Transition, ValueRadix,
    WaveSignal, format_time_ps,
};
use gpui_kit::{component::ActiveTheme, *};

use crate::ui::waveform_graph::{
    DragPanInteraction, normalize_y, paint_time_ruler, paint_vertical_marker, pick_tick_step_ps,
    shape_cached_label,
};

const MAX_CACHED_WAVEFORM_ROWS: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct WaveformRowCacheKey {
    signal_ptr: usize,
    transitions_len: usize,
    radix_key: u8,
    signed: bool,
    enum_table_ptr: usize,
    analog_range_bits: Option<(u64, u64)>,
    view_start_bits: u64,
    view_end_bits: u64,
    duration_ps: u64,
    origin_x_bits: u32,
    row_y_bits: u32,
    width_bits: u32,
    row_h_bits: u32,
    color_bits: [u32; 4],
    danger_bits: [u32; 4],
    warning_bits: [u32; 4],
    fg_bits: [u32; 4],
    font_family_hash: u64,
}

#[derive(Clone)]
struct CachedWaveformRow {
    signal: Weak<WaveSignal>,
    enum_table: Option<Weak<EnumStateTable>>,
    quads: Vec<(Bounds<Pixels>, Hsla)>,
    paths: Vec<(Path, Hsla)>,
    labels: Vec<(f32, f32, ShapedLine)>,
}

impl CachedWaveformRow {
    fn new(signal: &Arc<WaveSignal>, enum_table: Option<&Arc<EnumStateTable>>) -> Self {
        Self {
            signal: Arc::downgrade(signal),
            enum_table: enum_table.map(Arc::downgrade),
            quads: Vec::new(),
            paths: Vec::new(),
            labels: Vec::new(),
        }
    }

    fn matches_identity(
        &self,
        signal: &Arc<WaveSignal>,
        enum_table: Option<&Arc<EnumStateTable>>,
    ) -> bool {
        let signal_matches = self
            .signal
            .upgrade()
            .is_some_and(|cached| Arc::ptr_eq(&cached, signal));
        if !signal_matches {
            return false;
        }
        match (&self.enum_table, enum_table) {
            (None, None) => true,
            (Some(weak), Some(expected)) => weak
                .upgrade()
                .is_some_and(|cached| Arc::ptr_eq(&cached, expected)),
            _ => false,
        }
    }

    fn paint(&self, window: &mut Window, cx: &mut App) {
        for &(bounds, color) in &self.quads {
            window.paint_quad(fill(bounds, color));
        }
        for (path, color) in &self.paths {
            window.paint_path(path.clone(), *color);
        }
        for (center_x, text_y, shaped) in &self.labels {
            let _ = shaped.paint(
                point(px(*center_x), px(*text_y)),
                px(14.0),
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
    }
}

thread_local! {
    static WAVEFORM_ROW_CACHE: RefCell<HashMap<WaveformRowCacheKey, CachedWaveformRow>> =
        RefCell::new(HashMap::new());
}

#[inline]
fn radix_key(radix: ValueRadix) -> u8 {
    match radix {
        ValueRadix::Binary => 0,
        ValueRadix::Hex => 1,
        ValueRadix::UnsignedDec => 2,
        ValueRadix::SignedDec => 3,
        ValueRadix::Ascii => 4,
        ValueRadix::Analog => 5,
        ValueRadix::Enum => 6,
    }
}

#[inline]
fn hsla_bits(c: Hsla) -> [u32; 4] {
    [c.h.to_bits(), c.s.to_bits(), c.l.to_bits(), c.a.to_bits()]
}

fn hash_font_family(family: &SharedString) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    family.hash(&mut hasher);
    hasher.finish()
}

use super::state::{SimulationModel, VisibleRow, WaveformViewport};

pub(crate) const RULER_HEIGHT_PX: f32 = 28.0;
pub(crate) const ROW_HEIGHT_PX: f32 = 26.0;

#[derive(Clone, Copy)]
pub(crate) struct WaveformPalette {
    pub(crate) background: Hsla,
    pub(crate) foreground: Hsla,
    pub(crate) muted: Hsla,
    pub(crate) muted_foreground: Hsla,
    pub(crate) border: Hsla,
    pub(crate) primary: Hsla,
    pub(crate) info: Hsla,
    pub(crate) success: Hsla,
    pub(crate) warning: Hsla,
    pub(crate) danger: Hsla,
}

impl WaveformPalette {
    pub(crate) fn from_theme(theme: &gpui_kit::component::Theme) -> Self {
        Self {
            background: theme.background,
            foreground: theme.foreground,
            muted: theme.muted,
            muted_foreground: theme.muted_foreground,
            border: theme.border,
            primary: theme.primary,
            info: theme.info,
            success: theme.success,
            warning: theme.warning,
            danger: theme.danger,
        }
    }
}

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
        let (theme, mono_font) = {
            let t = cx.theme();
            (
                WaveformPalette::from_theme(t),
                font(t.mono_font_family.clone()),
            )
        };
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
                        numeric_range,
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
                    let base_color = signal_color_palette(signal, theme);
                    let stroke_color = if signal.is_static && !signal.is_clock {
                        base_color.alpha(0.58)
                    } else {
                        base_color
                    };
                    paint_signal_row_with_palette(
                        row_bounds,
                        signal,
                        *radix,
                        signal.signed,
                        enum_table.as_ref(),
                        *numeric_range,
                        &viewport,
                        stroke_color,
                        &mono_font,
                        theme,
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

pub(crate) fn signal_color_palette(signal: &WaveSignal, theme: WaveformPalette) -> Hsla {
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
pub(crate) fn paint_signal_row_with_palette(
    row_bounds: Bounds<Pixels>,
    signal: &Arc<WaveSignal>,
    radix: ValueRadix,
    signed: bool,
    enum_table: Option<&Arc<EnumStateTable>>,
    cached_numeric_range: Option<(f64, f64)>,
    viewport: &WaveformViewport,
    color: Hsla,
    mono_font: &Font,
    theme: WaveformPalette,
    window: &mut Window,
    cx: &mut App,
) {
    if signal.transitions.is_empty() {
        return;
    }

    let analog_range_bits = if radix == ValueRadix::Analog {
        cached_numeric_range.map(|(lo, hi)| (lo.to_bits(), hi.to_bits()))
    } else {
        None
    };
    let cache_key = WaveformRowCacheKey {
        signal_ptr: Arc::as_ptr(signal) as usize,
        transitions_len: signal.transitions.len(),
        radix_key: radix_key(radix),
        signed,
        enum_table_ptr: enum_table.map_or(0, |t| Arc::as_ptr(t) as usize),
        analog_range_bits,
        view_start_bits: viewport.view_start_ps.to_bits(),
        view_end_bits: viewport.view_end_ps.to_bits(),
        duration_ps: viewport.duration_ps,
        origin_x_bits: f32::from(row_bounds.origin.x).to_bits(),
        row_y_bits: f32::from(row_bounds.origin.y).to_bits(),
        width_bits: f32::from(row_bounds.size.width).to_bits(),
        row_h_bits: f32::from(row_bounds.size.height).to_bits(),
        color_bits: hsla_bits(color),
        danger_bits: hsla_bits(theme.danger),
        warning_bits: hsla_bits(theme.warning),
        fg_bits: hsla_bits(theme.foreground),
        font_family_hash: hash_font_family(&mono_font.family),
    };

    let cached = WAVEFORM_ROW_CACHE.with(|cache| {
        cache
            .borrow()
            .get(&cache_key)
            .filter(|entry| entry.matches_identity(signal, enum_table))
            .cloned()
    });
    if let Some(row) = cached {
        row.paint(window, cx);
        return;
    }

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

    let mut built = CachedWaveformRow::new(signal, enum_table);
    let render_as_enum_bus = radix == ValueRadix::Enum && enum_table.is_some();
    if signal.bits <= 1 && !render_as_enum_bus {
        build_single_bit_trace(
            row_bounds,
            slice,
            signal.is_clock,
            viewport,
            color,
            theme,
            &mut built,
        );
    } else if radix == ValueRadix::Analog {
        build_analog_trace(
            row_bounds,
            signal,
            slice,
            signed,
            cached_numeric_range,
            viewport,
            color,
            theme,
            &mut built,
        );
    } else {
        build_bus_trace(
            row_bounds,
            slice,
            radix,
            signed,
            enum_table.map(Arc::as_ref),
            viewport,
            color,
            mono_font,
            theme,
            window,
            &mut built,
        );
    }

    built.paint(window, cx);
    WAVEFORM_ROW_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if map.len() >= MAX_CACHED_WAVEFORM_ROWS {
            // Reclaim dropped waveforms first before falling back to a full clear.
            map.retain(|_, entry| entry.signal.strong_count() > 0);
            if map.len() >= MAX_CACHED_WAVEFORM_ROWS {
                map.clear();
            }
        }
        map.insert(cache_key, built);
    });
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

/// Advances `j` past a contiguous burst of dense sub-pixel transitions whose
/// individual widths are `< break_width_px`, using binary search (`partition_point`)
/// to jump across pixel buckets in O(log N) when thousands of transitions fall
/// within the visible window.
fn advance_dense_burst(
    slice: &[Transition],
    start_j: usize,
    initial_end_x: f32,
    break_width_px: f32,
    viewport: &WaveformViewport,
    width_px: f32,
) -> (usize, f32) {
    let mut j = start_j;
    let mut band_end = initial_end_x;
    let bucket_px = (break_width_px * 0.8).max(1.5);

    while j < slice.len() {
        let (nx0, nx1) = segment_x_span(slice, j, viewport, width_px);
        if nx1 - nx0 >= break_width_px {
            break;
        }
        band_end = band_end.max(nx1);

        // If many transitions remain and the next pixel bucket contains multiple
        // transitions, jump directly to the last transition in that bucket:
        // none of the skipped transitions can be wider than `bucket_px < break_width_px`.
        if j + 8 < slice.len() {
            let bucket_end_x = (nx0 + bucket_px).min(width_px);
            let bucket_end_ps = viewport.x_to_time_ps(bucket_end_x, width_px);
            let rel_end = slice[j + 1..].partition_point(|t| t.time_ps <= bucket_end_ps);
            if rel_end >= 2 {
                let last_in_bucket = j + rel_end;
                let (bx0, _) = segment_x_span(slice, last_in_bucket, viewport, width_px);
                // Guard against `x_to_time_ps` rounding up past `break_width_px`
                // at high zoom (~1-3 px/ps) with same-timestamp transitions.
                if bx0 - nx0 < break_width_px {
                    band_end = band_end.max(bx0);
                    j = last_in_bucket;
                    continue;
                }
            }
        }
        j += 1;
    }

    (j, band_end)
}

fn build_single_bit_trace(
    row_bounds: Bounds<Pixels>,
    slice: &[Transition],
    is_clock: bool,
    viewport: &WaveformViewport,
    color: Hsla,
    theme: WaveformPalette,
    out: &mut CachedWaveformRow,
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
            let (j, band_end) = advance_dense_burst(slice, i + 1, x1, 2.5, viewport, width_px);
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
            out.quads.push((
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
                    out.quads.push((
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
                out.quads.push((
                    Bounds::new(
                        point(px(origin_x + x0), px(y_hi)),
                        size(px(x1 - x0), px(y_lo - y_hi)),
                    ),
                    theme.danger.alpha(0.28),
                ));
                out.quads.push((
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
                    out.quads.push((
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
        out.paths.push((path, color));
    }
}

#[allow(clippy::too_many_arguments)]
fn push_hex_capsule(
    builder: &mut PathBuilder,
    left_x: f32,
    right_x: f32,
    slope: f32,
    y_top: f32,
    y_mid: f32,
    y_bot: f32,
    close: bool,
) {
    builder.move_to(point(px(left_x), px(y_mid)));
    builder.line_to(point(px(left_x + slope), px(y_top)));
    builder.line_to(point(px(right_x - slope), px(y_top)));
    builder.line_to(point(px(right_x), px(y_mid)));
    builder.line_to(point(px(right_x - slope), px(y_bot)));
    builder.line_to(point(px(left_x + slope), px(y_bot)));
    if close {
        builder.close();
    } else {
        builder.line_to(point(px(left_x), px(y_mid)));
    }
}

#[allow(clippy::too_many_arguments)]
fn build_bus_trace(
    row_bounds: Bounds<Pixels>,
    slice: &[Transition],
    radix: ValueRadix,
    signed: bool,
    enum_table: Option<&EnumStateTable>,
    viewport: &WaveformViewport,
    color: Hsla,
    mono_font: &Font,
    theme: WaveformPalette,
    window: &Window,
    out: &mut CachedWaveformRow,
) {
    let origin_x = f32::from(row_bounds.origin.x);
    let origin_y = f32::from(row_bounds.origin.y);
    let width_px = f32::from(row_bounds.size.width);
    let row_h = f32::from(row_bounds.size.height);
    let y_top = origin_y + 4.0;
    let y_bot = origin_y + row_h - 4.0;
    let y_mid = (y_top + y_bot) * 0.5;

    // Batch all bus capsule fills and outlines per row into at most 5 PathBuilders
    // instead of building 2 separate path tessellations per segment.
    let mut fill_normal = PathBuilder::fill();
    let mut has_fill_normal = false;
    let mut fill_enum = PathBuilder::fill();
    let mut has_fill_enum = false;
    let mut fill_x = PathBuilder::fill();
    let mut has_fill_x = false;
    let mut outline_normal = PathBuilder::stroke(px(1.2));
    let mut has_outline_normal = false;
    let mut outline_x = PathBuilder::stroke(px(1.2));
    let mut has_outline_x = false;

    let normal_text_color = theme.foreground.alpha(0.92);

    let mut i = 0usize;
    while i < slice.len() {
        let (x0, x1) = segment_x_span(slice, i, viewport, width_px);
        let seg_w = x1 - x0;

        // Coalesce ultra-dense or sub-pixel bus transitions (< 4.5 px, including
        // zero-pixel bursts in multi-second traces) into a visible activity band.
        if seg_w < 4.5 && (i + 1 < slice.len() || (i > 0 && seg_w > 0.0)) {
            let band_start = x0;
            let (j, band_end) = advance_dense_burst(slice, i + 1, x1, 5.0, viewport, width_px);
            let burst_len = j - i;
            // Check for X values accurately on small bursts and with bounded sampling on huge bursts.
            let any_x = if burst_len <= 64 {
                slice[i..j].iter().any(|t| t.value.has_x())
            } else {
                let stride = (burst_len / 64).max(1);
                slice[i..j].iter().step_by(stride).any(|t| t.value.has_x())
                    || slice[j - 1].value.has_x()
            };
            let raw_w = (band_end - band_start).max(0.0);
            let draw_w = raw_w.max(2.0).min(width_px);
            let draw_x = band_start.min((width_px - draw_w).max(0.0));
            let band_color = if any_x { theme.danger } else { color };
            let alpha = if raw_w < 3.0 { 0.65 } else { 0.28 };
            out.quads.push((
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
                out.quads.push((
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
        let slope = 4.0_f32.min(seg_w * 0.35);
        let left_x = origin_x + x0;
        let right_x = origin_x + x1;

        if has_x {
            push_hex_capsule(
                &mut fill_x,
                left_x,
                right_x,
                slope,
                y_top,
                y_mid,
                y_bot,
                true,
            );
            has_fill_x = true;
            push_hex_capsule(
                &mut outline_x,
                left_x,
                right_x,
                slope,
                y_top,
                y_mid,
                y_bot,
                false,
            );
            has_outline_x = true;
        } else {
            if is_decoded_enum {
                push_hex_capsule(
                    &mut fill_enum,
                    left_x,
                    right_x,
                    slope,
                    y_top,
                    y_mid,
                    y_bot,
                    true,
                );
                has_fill_enum = true;
            } else {
                push_hex_capsule(
                    &mut fill_normal,
                    left_x,
                    right_x,
                    slope,
                    y_top,
                    y_mid,
                    y_bot,
                    true,
                );
                has_fill_normal = true;
            }
            push_hex_capsule(
                &mut outline_normal,
                left_x,
                right_x,
                slope,
                y_top,
                y_mid,
                y_bot,
                false,
            );
            has_outline_normal = true;
        }

        // Value label inside capsule when there's comfortable breathing room
        let inner_w = seg_w - slope * 2.0 - 6.0;
        if inner_w >= 18.0 {
            let raw_text = value.format_with_enum(radix, signed, enum_table);
            let label = elide_monospace(&raw_text, inner_w, 6.8);
            if !label.is_empty() {
                let text_color = if has_x {
                    theme.danger
                } else {
                    normal_text_color
                };
                let shaped = shape_cached_label(&label, px(11.5), mono_font, text_color, window);
                let text_w = f32::from(shaped.width());
                if text_w <= inner_w + 2.0 {
                    let center_x = left_x + slope + 3.0 + (inner_w - text_w) * 0.5;
                    let text_y = origin_y + (row_h - 14.0) * 0.5;
                    out.labels.push((center_x, text_y, shaped));
                }
            }
        }

        i += 1;
    }

    if has_fill_normal && let Ok(path) = fill_normal.build() {
        out.paths.push((path, color.alpha(0.10)));
    }
    if has_fill_enum && let Ok(path) = fill_enum.build() {
        out.paths.push((path, color.alpha(0.16)));
    }
    if has_fill_x && let Ok(path) = fill_x.build() {
        out.paths.push((path, theme.danger.alpha(0.22)));
    }
    if has_outline_normal && let Ok(path) = outline_normal.build() {
        out.paths.push((path, color.alpha(0.88)));
    }
    if has_outline_x && let Ok(path) = outline_x.build() {
        out.paths.push((path, theme.danger.alpha(0.88)));
    }
}

#[allow(clippy::too_many_arguments)]
fn build_analog_trace(
    row_bounds: Bounds<Pixels>,
    signal: &WaveSignal,
    slice: &[Transition],
    signed: bool,
    cached_numeric_range: Option<(f64, f64)>,
    viewport: &WaveformViewport,
    color: Hsla,
    theme: WaveformPalette,
    out: &mut CachedWaveformRow,
) {
    let origin_x = f32::from(row_bounds.origin.x);
    let origin_y = f32::from(row_bounds.origin.y);
    let width_px = f32::from(row_bounds.size.width);
    let row_h = f32::from(row_bounds.size.height);
    let y_top = origin_y + 4.0;
    let y_bot = origin_y + row_h - 4.0;
    let (min_v, max_v) = cached_numeric_range
        .or_else(|| {
            if signed == signal.signed {
                signal.numeric_range()
            } else {
                let mut min_v = f64::INFINITY;
                let mut max_v = f64::NEG_INFINITY;
                for t in &signal.transitions {
                    if let Some(v) = t.value.to_f64(signed) {
                        min_v = min_v.min(v);
                        max_v = max_v.max(v);
                    }
                }
                (min_v <= max_v).then_some((min_v, max_v))
            }
        })
        .unwrap_or((0.0, 1.0));

    let mut stroke = PathBuilder::stroke(px(1.5));
    let mut has_stroke = false;
    let mut prev_y: Option<f32> = None;

    let max_segments = (width_px.ceil() as usize).saturating_mul(2).max(64);
    if slice.len() <= max_segments {
        for (i, transition) in slice.iter().enumerate() {
            let (x0, x1) = segment_x_span(slice, i, viewport, width_px);
            if x1 <= x0 {
                continue;
            }
            let Some(val) = transition.value.to_f64(signed) else {
                out.quads.push((
                    Bounds::new(
                        point(px(origin_x + x0), px(y_top)),
                        size(px(x1 - x0), px(y_bot - y_top)),
                    ),
                    theme.danger.alpha(0.24),
                ));
                prev_y = None;
                continue;
            };
            let y = normalize_y(val, min_v, max_v, y_top, y_bot);
            if y_bot > y {
                out.quads.push((
                    Bounds::new(
                        point(px(origin_x + x0), px(y)),
                        size(px(x1 - x0), px(y_bot - y)),
                    ),
                    color.alpha(0.12),
                ));
            }
            if prev_y.is_some() {
                stroke.line_to(point(px(origin_x + x0), px(y)));
            } else {
                stroke.move_to(point(px(origin_x + x0), px(y)));
            }
            stroke.line_to(point(px(origin_x + x1), px(y)));
            has_stroke = true;
            prev_y = Some(y);
        }
    } else {
        // Compute per-pixel column min/max envelope (exact for <= 64 transitions/col,
        // bounded 64-point stride + endpoints on ultra-dense columns) so zoomed-out
        // traces preserve signal swings and spikes cleanly in bounded CPU time.
        let cols = (width_px.ceil() as usize).max(32);
        let mut cur_idx = 0usize;
        for col in 0..cols {
            let x0 = col as f32;
            let x1 = ((col + 1) as f32).min(width_px);
            if x1 <= x0 {
                break;
            }
            let t0 = viewport.x_to_time_ps(x0, width_px);
            let t1 = viewport.x_to_time_ps(x1, width_px);
            while cur_idx + 1 < slice.len() && slice[cur_idx + 1].time_ps <= t0 {
                cur_idx += 1;
            }
            let mut end_idx = cur_idx + 1;
            if end_idx < slice.len() && slice[end_idx].time_ps < t1 {
                let rel = slice[end_idx..].partition_point(|t| t.time_ps < t1);
                end_idx += rel;
            }
            let col_slice = &slice[cur_idx..end_idx.min(slice.len())];
            let (col_min, col_max, col_first, col_last, any_invalid) =
                summarize_analog_column(col_slice, signed);
            cur_idx = end_idx.saturating_sub(1);

            if any_invalid {
                out.quads.push((
                    Bounds::new(
                        point(px(origin_x + x0), px(y_top)),
                        size(px(x1 - x0), px(y_bot - y_top)),
                    ),
                    theme.danger.alpha(0.24),
                ));
                prev_y = None;
                continue;
            }
            let (Some(v_min), Some(v_max), Some(v_first), Some(v_last)) =
                (col_min, col_max, col_first, col_last)
            else {
                prev_y = None;
                continue;
            };
            let y_top_val = normalize_y(v_max, min_v, max_v, y_top, y_bot);
            let y_bot_val = normalize_y(v_min, min_v, max_v, y_top, y_bot);
            let y_first = normalize_y(v_first, min_v, max_v, y_top, y_bot);
            let y_last = normalize_y(v_last, min_v, max_v, y_top, y_bot);

            if y_bot > y_top_val {
                out.quads.push((
                    Bounds::new(
                        point(px(origin_x + x0), px(y_top_val)),
                        size(px(x1 - x0), px(y_bot - y_top_val)),
                    ),
                    color.alpha(0.12),
                ));
            }
            if (y_bot_val - y_top_val) > 1.5 {
                out.quads.push((
                    Bounds::new(
                        point(px(origin_x + x0), px(y_top_val)),
                        size(px((x1 - x0).max(1.2)), px(y_bot_val - y_top_val)),
                    ),
                    color.alpha(0.45),
                ));
            }
            if prev_y.is_some() {
                stroke.line_to(point(px(origin_x + x0), px(y_first)));
            } else {
                stroke.move_to(point(px(origin_x + x0), px(y_first)));
            }
            if (y_bot_val - y_top_val) > 0.5 {
                let x_mid = (x0 + x1) * 0.5;
                stroke.line_to(point(px(origin_x + x_mid), px(y_top_val)));
                stroke.line_to(point(px(origin_x + x_mid), px(y_bot_val)));
            }
            stroke.line_to(point(px(origin_x + x1), px(y_last)));
            has_stroke = true;
            prev_y = Some(y_last);
        }
    }

    if has_stroke && let Ok(path) = stroke.build() {
        out.paths.push((path, color));
    }
}

fn summarize_analog_column(
    col_slice: &[Transition],
    signed: bool,
) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>, bool) {
    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    let mut first_v = None;
    let mut last_v = None;
    let mut any_invalid = false;
    // Sample up to 64 evenly distributed points plus exact endpoints if a single
    // pixel column contains thousands of transitions.
    let len = col_slice.len();
    let step = if len <= 64 { 1 } else { (len / 64).max(1) };
    let mut i = 0;
    while i < len {
        match col_slice[i].value.to_f64(signed) {
            Some(v) => {
                if first_v.is_none() {
                    first_v = Some(v);
                }
                last_v = Some(v);
                min_v = min_v.min(v);
                max_v = max_v.max(v);
            }
            None => any_invalid = true,
        }
        i += step;
    }
    if len > 0 && !(len - 1).is_multiple_of(step) {
        match col_slice[len - 1].value.to_f64(signed) {
            Some(v) => {
                if first_v.is_none() {
                    first_v = Some(v);
                }
                last_v = Some(v);
                min_v = min_v.min(v);
                max_v = max_v.max(v);
            }
            None => any_invalid = true,
        }
    }
    if min_v <= max_v {
        (Some(min_v), Some(max_v), first_v, last_v, any_invalid)
    } else {
        (None, None, None, None, any_invalid)
    }
}

fn elide_monospace(text: &str, max_width_px: f32, char_width_px: f32) -> Cow<'_, str> {
    let max_chars = (max_width_px / char_width_px).floor() as usize;
    if max_chars == 0 {
        return Cow::Borrowed("");
    }
    let count = text.chars().count();
    if count <= max_chars {
        return Cow::Borrowed(text);
    }
    if max_chars <= 2 {
        return Cow::Borrowed("");
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use alchitry_waveform::{BitState, SignalValueKind, Transition};

    use super::{
        WaveformViewport, advance_dense_burst, elide_monospace, segment_x_span,
        summarize_analog_column,
    };

    #[test]
    fn elides_narrow_bus_labels_cleanly() {
        assert_eq!(elide_monospace("0x5A", 40.0, 7.0), "0x5A");
        assert_eq!(elide_monospace("0xDEADBEEF", 36.0, 7.0), "0xDE…");
        assert_eq!(elide_monospace("0xDEADBEEF", 10.0, 7.0), "");
    }

    #[test]
    fn advance_dense_burst_does_not_overlap_following_wide_segment() {
        // 10 dense transitions within 1.5px, followed by a wide segment starting at x = 1.5px
        // (ending at x = 20px), followed by more transitions so the jump branch triggers.
        let mut slice = Vec::new();
        for i in 0..10u64 {
            slice.push(Transition {
                time_ps: i * 15,
                value: SignalValueKind::Bit(if i % 2 == 0 {
                    BitState::Zero
                } else {
                    BitState::One
                }),
            });
        }
        // Wide segment starting at t = 150ps (x = 1.5px) and ending at t = 2000ps (x = 20px)
        slice.push(Transition {
            time_ps: 150,
            value: SignalValueKind::Bit(BitState::One),
        });
        for k in 0..10u64 {
            slice.push(Transition {
                time_ps: 2000 + k * 100,
                value: SignalValueKind::Bit(BitState::Zero),
            });
        }
        let vp = WaveformViewport {
            duration_ps: 10_000,
            view_start_ps: 0.0,
            view_end_ps: 10_000.0,
            ..Default::default()
        };
        let width_px = 100.0;

        let (_, initial_end_x) = segment_x_span(&slice, 0, &vp, width_px);
        let (next_idx, band_end) =
            advance_dense_burst(&slice, 1, initial_end_x, 5.0, &vp, width_px);
        assert_eq!(next_idx, 10, "should stop at the wide segment index");
        let (wide_x0, _) = segment_x_span(&slice, 10, &vp, width_px);
        assert!(
            band_end <= wide_x0 + 1e-4,
            "dense band end ({band_end}) must not overlap wide segment start ({wide_x0})"
        );
    }

    #[test]
    fn summarize_analog_column_preserves_narrow_spikes_and_invalid_states() {
        let transitions = vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::Bits("00000000".to_owned()),
            },
            Transition {
                time_ps: 1,
                value: SignalValueKind::Bits("11111111".to_owned()),
            },
            Transition {
                time_ps: 2,
                value: SignalValueKind::Bits("00000000".to_owned()),
            },
        ];
        let (min_v, max_v, first_v, last_v, any_invalid) =
            summarize_analog_column(&transitions, false);
        assert_eq!(min_v, Some(0.0));
        assert_eq!(max_v, Some(255.0));
        assert_eq!(first_v, Some(0.0));
        assert_eq!(last_v, Some(0.0));
        assert!(!any_invalid);

        let with_x = vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::Bits("00000001".to_owned()),
            },
            Transition {
                time_ps: 1,
                value: SignalValueKind::Bits("0000xxxx".to_owned()),
            },
        ];
        let (_, _, _, _, any_invalid_x) = summarize_analog_column(&with_x, false);
        assert!(any_invalid_x);
    }
}
