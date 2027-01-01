use std::{
    borrow::Cow,
    cell::RefCell,
    collections::HashMap,
    hash::{Hash, Hasher},
    rc::Rc,
    sync::{Arc, Weak},
};

use alchitry_waveform::{
    BitState, EnumStateTable, LoadedWaveform, SignalRole, TransitionsId, TransitionsKey,
    ValueRadix, WaveSignal, WaveTransitions, format_time_ps,
};
use gpui_kit::{component::ActiveTheme, *};

use crate::ui::waveform_graph::{
    DragPanInteraction, normalize_y, paint_time_ruler, paint_vertical_marker, pick_tick_step_ps,
    shape_cached_label,
};

const MAX_CACHED_WAVEFORM_ROWS: usize = 256;

const SINGLE_BIT_LINE_W: f32 = 1.5;
const CLOCK_LINE_W: f32 = 1.1;
const SINGLE_BIT_CENTERLINE_H: f32 = 1.2;
const SINGLE_BIT_DENSE_PX: f32 = 2.0;
const SINGLE_BIT_BREAK_PX: f32 = 2.5;
const SINGLE_BIT_DENSE_COL_STEP_PX: f32 = 2.0;
const BUS_DENSE_PX: f32 = 4.5;
const BUS_BREAK_PX: f32 = 5.0;
const BUS_OUTLINE_W: f32 = 1.2;
const BUS_Z_LINE_H: f32 = 1.25;
const BUS_MIN_LABEL_INNER_W: f32 = 18.0;
const ANALOG_LINE_W: f32 = 1.5;
const ANALOG_DENSE_COL_STEP_PX: f32 = 1.0;
const ACTIVITY_BAND_MIN_W: f32 = 2.0;
const ACTIVITY_BAND_NARROW_PX: f32 = 3.0;
const ACTIVITY_BAND_NARROW_ALPHA: f32 = 0.65;
const ACTIVITY_BAND_BIT_WIDE_ALPHA: f32 = 0.30;
const ACTIVITY_BAND_BUS_WIDE_ALPHA: f32 = 0.28;
const ACTIVITY_BAND_CLOCK_ALPHA: f32 = 0.16;
const EDGE_SNAP_THRESHOLD_PX: f32 = 7.0;

/// Per-row slot key (identity + render settings only, excluding viewport coordinates so
/// horizontal pan/zoom overwrites each visible row's entry in place instead of thrashing).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RowCacheSlotKey {
    transitions_key: TransitionsKey,
    bit_index: Option<u32>,
    is_clock: bool,
    bits: u32,
    radix_key: u8,
    signed: bool,
    enum_table_ptr: usize,
    color_bits: [u32; 4],
    danger_bits: [u32; 4],
    warning_bits: [u32; 4],
    fg_bits: [u32; 4],
    font_family_hash: u64,
}

/// Viewport and data-length fingerprint checked on a slot hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowCacheViewportSig {
    transitions_len: usize,
    transitions_first_ps: u64,
    transitions_last_ps: u64,
    analog_range_bits: Option<(u64, u64)>,
    view_start_bits: u64,
    view_end_bits: u64,
    end_time_ps: u64,
    origin_x_bits: u32,
    width_bits: u32,
    row_h_bits: u32,
}

struct CachedWaveformRow {
    transitions: TransitionsId,
    enum_table: Option<Weak<EnumStateTable>>,
    viewport_sig: RowCacheViewportSig,
    cached_origin_y: f32,
    quads: Vec<PaintQuad>,
    paths: Vec<(Path, Hsla)>,
    labels: Vec<(f32, f32, ShapedLine)>,
}

impl CachedWaveformRow {
    fn new(
        transitions: &WaveTransitions,
        enum_table: Option<&Arc<EnumStateTable>>,
        viewport_sig: RowCacheViewportSig,
        cached_origin_y: f32,
    ) -> Self {
        Self {
            transitions: transitions.identity_id(),
            enum_table: enum_table.map(Arc::downgrade),
            viewport_sig,
            cached_origin_y,
            quads: Vec::new(),
            paths: Vec::new(),
            labels: Vec::new(),
        }
    }

    #[inline]
    fn push_fill(&mut self, bounds: Bounds<Pixels>, color: Hsla) {
        self.quads.push(fill(bounds, color));
    }

    fn matches_hit(
        &self,
        transitions: &WaveTransitions,
        enum_table: Option<&Arc<EnumStateTable>>,
        viewport_sig: RowCacheViewportSig,
        current_origin_y: f32,
    ) -> bool {
        if self.viewport_sig != viewport_sig {
            return false;
        }
        // Batched GPUI `Path`s (classic hexagonal bus capsules) bake screen-space Y coordinates,
        // so rows with paths require matching `origin_y`, while quad-only rows (1-bit, analog,
        // dense bands) translate freely by `dy` on vertical scroll.
        if !self.paths.is_empty() && (current_origin_y - self.cached_origin_y).abs() >= 1e-4 {
            return false;
        }
        if !self.transitions.matches(transitions) {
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

    fn paint(&self, current_origin_y: f32, window: &mut Window, cx: &mut App) {
        let dy = current_origin_y - self.cached_origin_y;
        if dy.abs() < 1e-4 {
            for q in &self.quads {
                window.paint_quad(q.clone());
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
        } else {
            debug_assert!(
                self.paths.is_empty(),
                "rows with screen-space paths must not be Y-translated"
            );
            let dy_px = px(dy);
            for q in &self.quads {
                let mut shifted = q.clone();
                shifted.bounds.origin.y += dy_px;
                window.paint_quad(shifted);
            }
            for (center_x, text_y, shaped) in &self.labels {
                let _ = shaped.paint(
                    point(px(*center_x), px(*text_y + dy)),
                    px(14.0),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        }
    }
}

thread_local! {
    static WAVEFORM_ROW_CACHE: RefCell<HashMap<RowCacheSlotKey, CachedWaveformRow>> =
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

use super::state::{SimulationModel, VisibleRow, WaveformTimeWindow};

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

        let (viewport, selected_signal_id) = {
            let sim = self.simulation.borrow();
            (
                sim.viewport.time_window(),
                sim.viewport.selected_signal_id.clone(),
            )
        };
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
                    viewport,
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
                                selected_signal_id.as_deref() == Some(signal.id.as_str());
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
                    viewport,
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
                    let stroke_color = if signal.is_static_if_loaded().unwrap_or(false)
                        && !signal.is_clock_without_loading()
                    {
                        base_color.alpha(0.58)
                    } else {
                        base_color
                    };
                    paint_signal_row_with_palette(
                        row_bounds,
                        signal,
                        None,
                        *radix,
                        signal.signed,
                        enum_table.as_ref(),
                        *numeric_range,
                        viewport,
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
                        if signal.is_loaded() {
                            let tw = model.viewport.time_window();
                            if let Some(snapped) = snap_to_nearest_edge(
                                signal,
                                None,
                                tw,
                                local_x,
                                width_px,
                                EDGE_SNAP_THRESHOLD_PX,
                            ) {
                                clicked_ps = snapped;
                            }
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

/// Soft-snaps `click_x` to the closest real transition edge of `signal` (or bit `bit_index`
/// of `signal`) within `threshold_px`, skipping phantom sibling transitions on zero-copy slices.
pub(crate) fn snap_to_nearest_edge(
    signal: &WaveSignal,
    bit_index: Option<u32>,
    viewport: WaveformTimeWindow,
    click_x: f32,
    width_px: f32,
    threshold_px: f32,
) -> Option<u64> {
    let raw_ps = viewport.x_to_time_ps(click_x, width_px);
    let candidates = match bit_index {
        Some(bit) => [
            signal.prev_bit_edge(raw_ps.saturating_add(1), bit),
            signal.next_bit_edge(raw_ps, bit),
        ],
        None => [
            signal.prev_edge(raw_ps.saturating_add(1)),
            signal.next_edge(raw_ps),
        ],
    };
    let mut best: Option<(f32, u64)> = None;
    for edge_ps in candidates.into_iter().flatten() {
        let x = viewport.time_to_x(edge_ps as f64, width_px);
        let dist = (x - click_x).abs();
        if dist <= threshold_px && best.is_none_or(|(best_dist, _)| dist < best_dist) {
            best = Some((dist, edge_ps));
        }
    }
    best.map(|(_, t)| t)
}

pub(crate) fn signal_color_palette(signal: &WaveSignal, theme: WaveformPalette) -> Hsla {
    match signal.role_without_loading() {
        SignalRole::Clock => theme.muted_foreground.alpha(0.75),
        SignalRole::Input => theme.info,
        SignalRole::Output => theme.primary,
        SignalRole::InOut => rgb(0xb87be8).into(),
        SignalRole::Internal => theme.success.alpha(0.85),
    }
}

pub(crate) fn paint_ruler(
    bounds: Bounds<Pixels>,
    viewport: WaveformTimeWindow,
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
    viewport: WaveformTimeWindow,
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

fn paint_loading_row_placeholder(
    row_bounds: Bounds<Pixels>,
    mono_font: &Font,
    theme: WaveformPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let origin_x = f32::from(row_bounds.origin.x);
    let origin_y = f32::from(row_bounds.origin.y);
    let width_px = f32::from(row_bounds.size.width);
    let row_h = f32::from(row_bounds.size.height);
    let bar_h = 8.0_f32.min((row_h - 8.0).max(2.0));
    let bar_y = origin_y + (row_h - bar_h) * 0.5;
    let pad_x = 8.0_f32;
    let bar_w = (width_px - pad_x * 2.0).max(0.0);
    if bar_w > 4.0 {
        window.paint_quad(quad(
            Bounds::new(
                point(px(origin_x + pad_x), px(bar_y)),
                size(px(bar_w), px(bar_h)),
            ),
            px(3.0),
            theme.muted.alpha(0.32),
            px(0.0),
            transparent_black(),
            BorderStyle::Solid,
        ));
    }
    if width_px >= 72.0 {
        let shaped = shape_cached_label(
            "Loading…",
            px(11.0),
            mono_font,
            theme.muted_foreground.alpha(0.85),
            window,
        );
        let text_y = origin_y + (row_h - 14.0) * 0.5;
        let _ = shaped.paint(
            point(px(origin_x + pad_x + 6.0), px(text_y)),
            px(14.0),
            TextAlign::Left,
            None,
            window,
            cx,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_signal_row_with_palette(
    row_bounds: Bounds<Pixels>,
    signal: &Arc<WaveSignal>,
    bit_index: Option<u32>,
    radix: ValueRadix,
    signed: bool,
    enum_table: Option<&Arc<EnumStateTable>>,
    cached_numeric_range: Option<(f64, f64)>,
    viewport: WaveformTimeWindow,
    color: Hsla,
    mono_font: &Font,
    theme: WaveformPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let transitions = &signal.transitions;
    if !transitions.is_loaded() {
        paint_loading_row_placeholder(row_bounds, mono_font, theme, window, cx);
        return;
    }
    let len = transitions.len();
    if len == 0 {
        return;
    }

    let origin_y = f32::from(row_bounds.origin.y);
    let effective_radix = if bit_index.is_some() {
        ValueRadix::Binary
    } else {
        radix
    };
    let effective_enum = if bit_index.is_some() {
        None
    } else {
        enum_table
    };
    let analog_range_bits = if bit_index.is_none() && effective_radix == ValueRadix::Analog {
        cached_numeric_range.map(|(lo, hi)| (lo.to_bits(), hi.to_bits()))
    } else {
        None
    };
    let is_clock = signal.is_clock_without_loading() && bit_index.is_none();

    let slot_key = RowCacheSlotKey {
        transitions_key: transitions.cache_key(),
        bit_index,
        is_clock,
        bits: if bit_index.is_some() { 1 } else { signal.bits },
        radix_key: radix_key(effective_radix),
        signed,
        enum_table_ptr: effective_enum.map_or(0, |t| Arc::as_ptr(t) as usize),
        color_bits: hsla_bits(color),
        danger_bits: hsla_bits(theme.danger),
        warning_bits: hsla_bits(theme.warning),
        fg_bits: hsla_bits(theme.foreground),
        font_family_hash: hash_font_family(&mono_font.family),
    };
    let viewport_sig = RowCacheViewportSig {
        transitions_len: len,
        transitions_first_ps: transitions.time_at(0).unwrap_or(0),
        transitions_last_ps: transitions.time_at(len - 1).unwrap_or(0),
        analog_range_bits,
        view_start_bits: viewport.view_start_ps.to_bits(),
        view_end_bits: viewport.view_end_ps.to_bits(),
        end_time_ps: viewport.end_time_ps,
        origin_x_bits: f32::from(row_bounds.origin.x).to_bits(),
        width_bits: f32::from(row_bounds.size.width).to_bits(),
        row_h_bits: f32::from(row_bounds.size.height).to_bits(),
    };

    let painted_from_cache = WAVEFORM_ROW_CACHE.with(|cache| {
        let map = cache.borrow();
        if let Some(entry) = map.get(&slot_key)
            && entry.matches_hit(transitions, effective_enum, viewport_sig, origin_y)
        {
            entry.paint(origin_y, window, cx);
            return true;
        }
        false
    });
    if painted_from_cache {
        return;
    }

    let start_ps = viewport.view_start_ps.max(0.0) as u64;
    let end_ps = viewport
        .view_end_ps
        .ceil()
        .clamp(0.0, viewport.end_time_ps as f64) as u64;

    // Find the first transition active at or before `view_start_ps`.
    let first_after_start = transitions.partition_point_time_le(start_ps);
    let start_idx = first_after_start.saturating_sub(1);
    let end_idx = transitions
        .partition_point_time_le(end_ps)
        .min(len)
        .max((start_idx + 1).min(len));

    if start_idx >= end_idx {
        return;
    }

    let mut built = CachedWaveformRow::new(transitions, effective_enum, viewport_sig, origin_y);
    let render_as_enum_bus =
        bit_index.is_none() && effective_radix == ValueRadix::Enum && effective_enum.is_some();
    if bit_index.is_some() || (signal.bits <= 1 && !render_as_enum_bus) {
        build_single_bit_trace(
            row_bounds,
            transitions,
            start_idx,
            end_idx,
            bit_index,
            is_clock,
            viewport,
            color,
            theme,
            &mut built,
        );
    } else if effective_radix == ValueRadix::Analog {
        build_analog_trace(
            row_bounds,
            signal,
            start_idx,
            end_idx,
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
            transitions,
            start_idx,
            end_idx,
            effective_radix,
            signed,
            effective_enum.map(Arc::as_ref),
            viewport,
            color,
            mono_font,
            theme,
            window,
            &mut built,
        );
    }

    built.paint(origin_y, window, cx);
    WAVEFORM_ROW_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if !map.contains_key(&slot_key) && map.len() >= MAX_CACHED_WAVEFORM_ROWS {
            // Reclaim dropped waveforms first before falling back to a full clear.
            map.retain(|_, entry| entry.transitions.strong_count() > 0);
            if map.len() >= MAX_CACHED_WAVEFORM_ROWS {
                map.clear();
            }
        }
        map.insert(slot_key, built);
    });
}

#[inline]
fn segment_x_span(
    transitions: &WaveTransitions,
    idx: usize,
    end_idx: usize,
    viewport: WaveformTimeWindow,
    width_px: f32,
) -> (f32, f32) {
    let t0 = transitions.time_at(idx).unwrap_or(0) as f64;
    let t1 = if idx + 1 < end_idx {
        transitions.time_at(idx + 1).unwrap_or(viewport.end_time_ps) as f64
    } else {
        viewport.end_time_ps as f64
    };
    let x0 = viewport.time_to_x(t0, width_px).clamp(0.0, width_px);
    let x1 = viewport.time_to_x(t1, width_px).clamp(0.0, width_px);
    (x0, x1)
}

/// Advances `j` past a contiguous burst of dense sub-pixel transitions whose
/// individual widths are `< break_width_px`, using binary search (`partition_point_time_from`)
/// to jump across pixel buckets in O(log N) when thousands of transitions fall
/// within the visible window.
fn advance_dense_burst(
    transitions: &WaveTransitions,
    start_j: usize,
    end_idx: usize,
    initial_end_x: f32,
    break_width_px: f32,
    viewport: WaveformTimeWindow,
    width_px: f32,
) -> (usize, f32) {
    let mut j = start_j;
    let mut band_end = initial_end_x;
    let bucket_px = (break_width_px * 0.8).max(1.5);

    // Leapfrog contiguous dense super-blocks/blocks/subchunks in O(1) via precomputed
    // `max_gap_ps` summaries before fine-grained pixel-bucket stepping.
    let break_span_ps = ((f64::from(break_width_px) / f64::from(width_px.max(1.0)))
        * viewport.visible_span_ps())
    .floor()
    .max(0.0) as u64;
    let safe_max_gap_ps = break_span_ps.saturating_sub(1);
    if safe_max_gap_ps > 0 && j + 1 < end_idx {
        let jumped = transitions.advance_dense_index(j, end_idx, safe_max_gap_ps);
        if jumped > j {
            if let Some(time_ps) = transitions.time_at(jumped) {
                let x = viewport
                    .time_to_x(time_ps as f64, width_px)
                    .clamp(0.0, width_px);
                band_end = band_end.max(x);
            }
            j = jumped;
        }
    }

    while j < end_idx {
        let (nx0, nx1) = segment_x_span(transitions, j, end_idx, viewport, width_px);
        if nx1 - nx0 >= break_width_px {
            break;
        }
        band_end = band_end.max(nx1);

        // If many transitions remain and the next pixel bucket contains multiple
        // transitions, jump directly to the last transition in that bucket:
        // none of the skipped transitions can be wider than `bucket_px < break_width_px`.
        if j + 8 < end_idx {
            let bucket_end_x = (nx0 + bucket_px).min(width_px);
            let bucket_end_ps = viewport.x_to_time_ps(bucket_end_x, width_px);
            let next_after_bucket = transitions
                .partition_point_time_from(j + 1, bucket_end_ps, true)
                .min(end_idx);
            let rel_end = next_after_bucket.saturating_sub(j + 1);
            if rel_end >= 2 {
                let last_in_bucket = j + rel_end;
                let (bx0, _) =
                    segment_x_span(transitions, last_in_bucket, end_idx, viewport, width_px);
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

#[allow(clippy::too_many_arguments)]
fn emit_single_bit_span(
    bit: BitState,
    x0: f32,
    x1: f32,
    origin_x: f32,
    y_hi: f32,
    y_lo: f32,
    y_mid: f32,
    line_w: f32,
    is_clock: bool,
    color: Hsla,
    theme: WaveformPalette,
    prev_y: &mut Option<f32>,
    out: &mut CachedWaveformRow,
) {
    if x1 <= x0 {
        return;
    }
    let half_w = line_w * 0.5;
    match bit {
        BitState::Zero => {
            if *prev_y == Some(y_hi) {
                out.push_fill(
                    Bounds::new(
                        point(px(origin_x + x0 - half_w), px(y_hi - half_w)),
                        size(px(line_w), px((y_lo - y_hi) + line_w)),
                    ),
                    color,
                );
            }
            out.push_fill(
                Bounds::new(
                    point(px(origin_x + x0), px(y_lo - half_w)),
                    size(px(x1 - x0), px(line_w)),
                ),
                color,
            );
            *prev_y = Some(y_lo);
        }
        BitState::One => {
            if !is_clock {
                out.push_fill(
                    Bounds::new(
                        point(px(origin_x + x0), px(y_hi)),
                        size(px(x1 - x0), px(y_lo - y_hi)),
                    ),
                    color.alpha(0.13),
                );
            }
            if *prev_y == Some(y_lo) {
                out.push_fill(
                    Bounds::new(
                        point(px(origin_x + x0 - half_w), px(y_hi - half_w)),
                        size(px(line_w), px((y_lo - y_hi) + line_w)),
                    ),
                    color,
                );
            }
            out.push_fill(
                Bounds::new(
                    point(px(origin_x + x0), px(y_hi - half_w)),
                    size(px(x1 - x0), px(line_w)),
                ),
                color,
            );
            *prev_y = Some(y_hi);
        }
        BitState::X => {
            out.push_fill(
                Bounds::new(
                    point(px(origin_x + x0), px(y_hi)),
                    size(px(x1 - x0), px(y_lo - y_hi)),
                ),
                theme.danger.alpha(0.28),
            );
            out.push_fill(
                Bounds::new(
                    point(px(origin_x + x0), px(y_mid - SINGLE_BIT_CENTERLINE_H * 0.5)),
                    size(px(x1 - x0), px(SINGLE_BIT_CENTERLINE_H)),
                ),
                theme.danger,
            );
            *prev_y = None;
        }
        BitState::Z => {
            let mut dash_x = x0;
            while dash_x < x1 {
                let dash_w = (x1 - dash_x).min(5.0);
                out.push_fill(
                    Bounds::new(
                        point(
                            px(origin_x + dash_x),
                            px(y_mid - SINGLE_BIT_CENTERLINE_H * 0.5),
                        ),
                        size(px(dash_w), px(SINGLE_BIT_CENTERLINE_H)),
                    ),
                    theme.warning.alpha(0.75),
                );
                dash_x += 8.0;
            }
            *prev_y = None;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_activity_band(
    x0: f32,
    x1: f32,
    origin_x: f32,
    width_px: f32,
    y_top: f32,
    y_bot: f32,
    color: Hsla,
    is_clock: bool,
    wide_alpha: f32,
    out: &mut CachedWaveformRow,
) {
    let raw_w = (x1 - x0).max(0.0);
    let draw_w = raw_w.max(ACTIVITY_BAND_MIN_W).min(width_px);
    let draw_x = x0.min((width_px - draw_w).max(0.0));
    let alpha = if is_clock {
        ACTIVITY_BAND_CLOCK_ALPHA
    } else if raw_w < ACTIVITY_BAND_NARROW_PX {
        ACTIVITY_BAND_NARROW_ALPHA
    } else {
        wide_alpha
    };
    out.push_fill(
        Bounds::new(
            point(px(origin_x + draw_x), px(y_top)),
            size(px(draw_w), px((y_bot - y_top).max(2.0))),
        ),
        color.alpha(alpha),
    );
}

#[allow(clippy::too_many_arguments)]
fn build_single_bit_trace(
    row_bounds: Bounds<Pixels>,
    transitions: &WaveTransitions,
    start_idx: usize,
    end_idx: usize,
    bit_index: Option<u32>,
    is_clock: bool,
    viewport: WaveformTimeWindow,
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
    let line_w = if is_clock {
        CLOCK_LINE_W
    } else {
        SINGLE_BIT_LINE_W
    };

    // Zero-copy 1-bit struct/array slices share their parent's transition index space, so
    // route them through bit_index = Some(0) to coalesce sibling-only parent changes cleanly.
    let bit_index = bit_index.or_else(|| transitions.is_slice().then_some(0));

    let visible_len = end_idx.saturating_sub(start_idx);
    let max_segments = (width_px.ceil() as usize).saturating_mul(2).max(64);

    if let Some(bit_pos) = bit_index {
        if visible_len > max_segments {
            build_single_bit_dense(
                transitions,
                start_idx,
                end_idx,
                bit_pos,
                origin_x,
                width_px,
                y_hi,
                y_lo,
                y_mid,
                line_w,
                is_clock,
                viewport,
                color,
                theme,
                out,
            );
        } else {
            build_single_bit_sparse_bit(
                transitions,
                start_idx,
                end_idx,
                bit_pos,
                origin_x,
                width_px,
                y_hi,
                y_lo,
                y_mid,
                line_w,
                is_clock,
                viewport,
                color,
                theme,
                out,
            );
        }
    } else {
        build_single_bit_plain(
            transitions,
            start_idx,
            end_idx,
            origin_x,
            width_px,
            y_hi,
            y_lo,
            y_mid,
            line_w,
            is_clock,
            viewport,
            color,
            theme,
            out,
        );
    }
}

/// Dense bit-sliced view over a multi-bit parent bus: uses per-column O(1)
/// `TransitionRangeSummary::summarize_bit` so quiet MSBs render as crisp flat
/// spans while toggling LSBs render as coalesced activity bands in O(width_px).
#[allow(clippy::too_many_arguments)]
fn build_single_bit_dense(
    transitions: &WaveTransitions,
    start_idx: usize,
    end_idx: usize,
    bit_pos: u32,
    origin_x: f32,
    width_px: f32,
    y_hi: f32,
    y_lo: f32,
    y_mid: f32,
    line_w: f32,
    is_clock: bool,
    viewport: WaveformTimeWindow,
    color: Hsla,
    theme: WaveformPalette,
    out: &mut CachedWaveformRow,
) {
    let col_step = SINGLE_BIT_DENSE_COL_STEP_PX;
    let cols = ((width_px / col_step).ceil() as usize).max(32);
    let t_init = viewport.x_to_time_ps(0.0, width_px);
    let after_init = transitions
        .partition_point_time_from(start_idx, t_init, true)
        .min(end_idx);
    let mut cur_idx = after_init.saturating_sub(1).max(start_idx);
    let mut prev_y: Option<f32> = None;
    let mut run_state: Option<(BitState, f32, f32)> = None;
    let mut band_span: Option<(f32, f32)> = None;

    let flush_run = |run: &mut Option<(BitState, f32, f32)>,
                     prev_y: &mut Option<f32>,
                     out: &mut CachedWaveformRow| {
        if let Some((bit, rx0, rx1)) = run.take() {
            emit_single_bit_span(
                bit, rx0, rx1, origin_x, y_hi, y_lo, y_mid, line_w, is_clock, color, theme, prev_y,
                out,
            );
        }
    };
    let flush_band =
        |band: &mut Option<(f32, f32)>, prev_y: &mut Option<f32>, out: &mut CachedWaveformRow| {
            if let Some((bx0, bx1)) = band.take() {
                push_activity_band(
                    bx0,
                    bx1,
                    origin_x,
                    width_px,
                    y_hi,
                    y_lo,
                    color,
                    is_clock,
                    ACTIVITY_BAND_BIT_WIDE_ALPHA,
                    out,
                );
                *prev_y = None;
            }
        };

    let bit_usize = bit_pos as usize;
    for col in 0..cols {
        let x0 = col as f32 * col_step;
        let x1 = ((col + 1) as f32 * col_step).min(width_px);
        if x1 <= x0 {
            break;
        }
        let t1 = viewport.x_to_time_ps(x1, width_px);
        let col_end = transitions
            .partition_point_time_from(cur_idx + 1, t1, false)
            .min(end_idx)
            .max((cur_idx + 1).min(end_idx));

        let col_bit = transitions
            .summarize_index_range(cur_idx, col_end)
            .and_then(|s| s.summarize_bit(bit_pos))
            .unwrap_or_else(|| {
                // Fallback for >64-bit or 4-state buses: zero-allocation bounded stride check.
                let len = col_end - cur_idx;
                let step = if len <= 32 { 1 } else { (len / 32).max(1) };
                let first = transitions
                    .bit_at(cur_idx, bit_usize)
                    .unwrap_or(BitState::X);
                let mut idx = cur_idx + step;
                while idx < col_end {
                    let b = transitions.bit_at(idx, bit_usize).unwrap_or(BitState::X);
                    if b != first {
                        return None;
                    }
                    idx += step;
                }
                let last = transitions
                    .bit_at(col_end - 1, bit_usize)
                    .unwrap_or(BitState::X);
                if last != first { None } else { Some(first) }
            });

        // Advance cur_idx so the next column begins at the transition active at `t1`.
        if col_end < end_idx && transitions.time_at(col_end) == Some(t1) {
            cur_idx = col_end;
        } else {
            cur_idx = col_end.saturating_sub(1).max(start_idx);
        }

        match col_bit {
            Some(bit) => {
                flush_band(&mut band_span, &mut prev_y, out);
                match &mut run_state {
                    Some((rbit, _, rx1)) if *rbit == bit => *rx1 = x1,
                    _ => {
                        flush_run(&mut run_state, &mut prev_y, out);
                        run_state = Some((bit, x0, x1));
                    }
                }
            }
            None => {
                flush_run(&mut run_state, &mut prev_y, out);
                match &mut band_span {
                    Some((_, bx1)) => *bx1 = x1,
                    None => band_span = Some((x0, x1)),
                }
            }
        }
    }
    flush_run(&mut run_state, &mut prev_y, out);
    flush_band(&mut band_span, &mut prev_y, out);
}

/// Sparse bit-sliced view: coalesces consecutive parent transitions where the
/// selected bit did not change and collapses dense `< 2px` bit-toggle runs into
/// a single activity band.
#[allow(clippy::too_many_arguments)]
fn build_single_bit_sparse_bit(
    transitions: &WaveTransitions,
    start_idx: usize,
    end_idx: usize,
    bit_pos: u32,
    origin_x: f32,
    width_px: f32,
    y_hi: f32,
    y_lo: f32,
    y_mid: f32,
    line_w: f32,
    is_clock: bool,
    viewport: WaveformTimeWindow,
    color: Hsla,
    theme: WaveformPalette,
    out: &mut CachedWaveformRow,
) {
    let mut prev_y: Option<f32> = None;
    let mut band_span: Option<(f32, f32)> = None;
    let flush_sparse_band =
        |band: &mut Option<(f32, f32)>, prev_y: &mut Option<f32>, out: &mut CachedWaveformRow| {
            if let Some((bx0, bx1)) = band.take() {
                push_activity_band(
                    bx0,
                    bx1,
                    origin_x,
                    width_px,
                    y_hi,
                    y_lo,
                    color,
                    is_clock,
                    ACTIVITY_BAND_BIT_WIDE_ALPHA,
                    out,
                );
                *prev_y = None;
            }
        };

    let bit_usize = bit_pos as usize;
    let mut i = start_idx;
    while i < end_idx {
        let Some(bit) = transitions.bit_at(i, bit_usize) else {
            break;
        };
        let (x0, mut x1) = segment_x_span(transitions, i, end_idx, viewport, width_px);
        let mut next_i = i + 1;
        while next_i < end_idx {
            let Some(next_bit) = transitions.bit_at(next_i, bit_usize) else {
                break;
            };
            if next_bit != bit {
                break;
            }
            let (_, nx1) = segment_x_span(transitions, next_i, end_idx, viewport, width_px);
            x1 = nx1;
            next_i += 1;
        }
        let seg_w = x1 - x0;
        if seg_w < SINGLE_BIT_DENSE_PX && (next_i < end_idx || (i > start_idx && seg_w > 0.0)) {
            match &mut band_span {
                Some((_, bx1)) => *bx1 = bx1.max(x1),
                None => band_span = Some((x0, x1)),
            }
        } else if x1 > x0 {
            flush_sparse_band(&mut band_span, &mut prev_y, out);
            emit_single_bit_span(
                bit,
                x0,
                x1,
                origin_x,
                y_hi,
                y_lo,
                y_mid,
                line_w,
                is_clock,
                color,
                theme,
                &mut prev_y,
                out,
            );
        }
        i = next_i;
    }
    flush_sparse_band(&mut band_span, &mut prev_y, out);
}

#[allow(clippy::too_many_arguments)]
fn build_single_bit_plain(
    transitions: &WaveTransitions,
    start_idx: usize,
    end_idx: usize,
    origin_x: f32,
    width_px: f32,
    y_hi: f32,
    y_lo: f32,
    y_mid: f32,
    line_w: f32,
    is_clock: bool,
    viewport: WaveformTimeWindow,
    color: Hsla,
    theme: WaveformPalette,
    out: &mut CachedWaveformRow,
) {
    let mut prev_y: Option<f32> = None;
    let mut i = start_idx;
    while i < end_idx {
        let (x0, x1) = segment_x_span(transitions, i, end_idx, viewport, width_px);
        let seg_w = x1 - x0;

        // Collapse ultra-dense or sub-pixel transitions (< 2px per segment,
        // including short UART/pin pulses in multi-second captures) into a
        // guaranteed-visible activity marker/band so pin changes never vanish.
        if seg_w < SINGLE_BIT_DENSE_PX && (i + 1 < end_idx || (i > start_idx && seg_w > 0.0)) {
            let band_start = x0;
            let (j, band_end) = advance_dense_burst(
                transitions,
                i + 1,
                end_idx,
                x1,
                SINGLE_BIT_BREAK_PX,
                viewport,
                width_px,
            );
            push_activity_band(
                band_start,
                band_end,
                origin_x,
                width_px,
                y_hi,
                y_lo,
                color,
                is_clock,
                ACTIVITY_BAND_BIT_WIDE_ALPHA,
                out,
            );
            prev_y = None;
            i = j;
            continue;
        }
        if x1 <= x0 {
            i += 1;
            continue;
        }

        let bit = transitions.bit_at(i, 0).unwrap_or(BitState::X);
        emit_single_bit_span(
            bit,
            x0,
            x1,
            origin_x,
            y_hi,
            y_lo,
            y_mid,
            line_w,
            is_clock,
            color,
            theme,
            &mut prev_y,
            out,
        );
        i += 1;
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
    transitions: &WaveTransitions,
    start_idx: usize,
    end_idx: usize,
    radix: ValueRadix,
    signed: bool,
    enum_table: Option<&EnumStateTable>,
    viewport: WaveformTimeWindow,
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
    let normal_text_color = theme.foreground.alpha(0.92);

    // Batch all classic hexagonal bus capsule fills and outlines per row into at most
    // 5 PathBuilders instead of building 2 separate path tessellations per segment.
    let mut fill_normal = PathBuilder::fill();
    let mut has_fill_normal = false;
    let mut fill_enum = PathBuilder::fill();
    let mut has_fill_enum = false;
    let mut fill_x = PathBuilder::fill();
    let mut has_fill_x = false;
    let mut outline_normal = PathBuilder::stroke(px(BUS_OUTLINE_W));
    let mut has_outline_normal = false;
    let mut outline_x = PathBuilder::stroke(px(BUS_OUTLINE_W));
    let mut has_outline_x = false;

    let is_slice = transitions.is_slice();
    let mut i = start_idx;
    while i < end_idx {
        let (x0, mut x1) = segment_x_span(transitions, i, end_idx, viewport, width_px);
        let mut next_i = i + 1;
        let mut seg_w = x1 - x0;

        // Coalesce ultra-dense or sub-pixel bus transitions (< 4.5 px, including
        // zero-pixel bursts in multi-second traces) into a visible activity band.
        if seg_w < BUS_DENSE_PX && (i + 1 < end_idx || (i > start_idx && seg_w > 0.0)) {
            let band_start = x0;
            let (j, band_end) = advance_dense_burst(
                transitions,
                i + 1,
                end_idx,
                x1,
                BUS_BREAK_PX,
                viewport,
                width_px,
            );
            let burst_summary = transitions.summarize_index_range(i, j);
            // If a zero-copy struct/array slice stayed completely constant across a dense burst
            // of sibling field changes, draw a solid bus capsule instead of fake hatching.
            if is_slice
                && burst_summary.is_some_and(|s| s.has_exact_u64_bits && s.bits_or == s.bits_and)
            {
                x1 = band_end;
                seg_w = x1 - x0;
                next_i = j;
            } else {
                // Exact O(1) hierarchical X-value detection across the entire burst.
                let any_x = burst_summary.is_some_and(|s| s.has_x);
                let band_color = if any_x { theme.danger } else { color };
                push_activity_band(
                    band_start,
                    band_end,
                    origin_x,
                    width_px,
                    y_top,
                    y_bot,
                    band_color,
                    false,
                    ACTIVITY_BAND_BUS_WIDE_ALPHA,
                    out,
                );
                i = j;
                continue;
            }
        }
        let Some(value_owned) = transitions.value_at_index(i) else {
            break;
        };
        if is_slice {
            while next_i < end_idx {
                let (nx0, nx1) = segment_x_span(transitions, next_i, end_idx, viewport, width_px);
                let n_w = nx1 - nx0;
                if n_w < BUS_DENSE_PX && next_i + 1 < end_idx {
                    let (j, _) = advance_dense_burst(
                        transitions,
                        next_i + 1,
                        end_idx,
                        nx1,
                        BUS_BREAK_PX,
                        viewport,
                        width_px,
                    );
                    if transitions
                        .summarize_index_range(next_i, j)
                        .is_some_and(|s| s.has_exact_u64_bits && s.bits_or == s.bits_and)
                        && transitions.value_at_index(next_i).as_ref() == Some(&value_owned)
                    {
                        next_i = j;
                        continue;
                    }
                    break;
                }
                if transitions.value_at_index(next_i).as_ref() == Some(&value_owned) {
                    next_i += 1;
                } else {
                    break;
                }
            }
            if next_i > i + 1 {
                let end_t = if next_i < end_idx {
                    transitions
                        .time_at(next_i)
                        .map_or(viewport.end_time_ps as f64, |t| t as f64)
                } else {
                    viewport.end_time_ps as f64
                };
                x1 = viewport.time_to_x(end_t, width_px).clamp(0.0, width_px);
                seg_w = x1 - x0;
            }
        }
        if seg_w <= 0.1 {
            i = next_i;
            continue;
        }
        let value = &value_owned;
        if value.is_all_z() {
            let mut dash_x = x0;
            while dash_x < x1 {
                let dash_w = (x1 - dash_x).min(5.0);
                out.push_fill(
                    Bounds::new(
                        point(px(origin_x + dash_x), px(y_mid - BUS_Z_LINE_H * 0.5)),
                        size(px(dash_w), px(BUS_Z_LINE_H)),
                    ),
                    theme.warning.alpha(0.8),
                );
                dash_x += 8.0;
            }
            i = next_i;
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
        if inner_w >= BUS_MIN_LABEL_INNER_W {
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

        i = next_i;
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
    start_idx: usize,
    end_idx: usize,
    signed: bool,
    cached_numeric_range: Option<(f64, f64)>,
    viewport: WaveformTimeWindow,
    color: Hsla,
    theme: WaveformPalette,
    out: &mut CachedWaveformRow,
) {
    let transitions = &signal.transitions;
    let origin_x = f32::from(row_bounds.origin.x);
    let origin_y = f32::from(row_bounds.origin.y);
    let width_px = f32::from(row_bounds.size.width);
    let row_h = f32::from(row_bounds.size.height);
    let y_top = origin_y + 4.0;
    let y_bot = origin_y + row_h - 4.0;
    let line_w = ANALOG_LINE_W;
    let half_w = line_w * 0.5;

    // O(1) numeric range from precomputed hierarchical summaries.
    let (min_v, max_v) = cached_numeric_range
        .or_else(|| signal.numeric_range_signed(signed))
        .unwrap_or((0.0, 1.0));

    let mut prev_y: Option<f32> = None;
    let visible_len = end_idx.saturating_sub(start_idx);
    let max_segments = (width_px.ceil() as usize).max(64);

    if visible_len <= max_segments {
        for i in start_idx..end_idx {
            let (x0, x1) = segment_x_span(transitions, i, end_idx, viewport, width_px);
            if x1 <= x0 {
                continue;
            }
            let Some(val) = transitions.to_f64_at(i, signed) else {
                out.push_fill(
                    Bounds::new(
                        point(px(origin_x + x0), px(y_top)),
                        size(px(x1 - x0), px(y_bot - y_top)),
                    ),
                    theme.danger.alpha(0.24),
                );
                prev_y = None;
                continue;
            };
            let y = normalize_y(val, min_v, max_v, y_top, y_bot);
            if y_bot > y {
                out.push_fill(
                    Bounds::new(
                        point(px(origin_x + x0), px(y)),
                        size(px(x1 - x0), px(y_bot - y)),
                    ),
                    color.alpha(0.12),
                );
            }
            if let Some(py) = prev_y
                && (py - y).abs() > 0.25
            {
                let v_top = py.min(y);
                let v_h = (py - y).abs() + line_w;
                out.push_fill(
                    Bounds::new(
                        point(px(origin_x + x0 - half_w), px(v_top - half_w)),
                        size(px(line_w), px(v_h)),
                    ),
                    color,
                );
            }
            out.push_fill(
                Bounds::new(
                    point(px(origin_x + x0), px(y - half_w)),
                    size(px(x1 - x0), px(line_w)),
                ),
                color,
            );
            prev_y = Some(y);
        }
    } else {
        // Compute exact 1px-column min/max envelopes in O(1) per column via
        // hierarchical TransitionRangeSummary, coalescing flat adjacent columns
        // and merging vertical connectors into the envelope bar to keep quad
        // counts bounded even across 25M+ transitions.
        let col_step = ANALOG_DENSE_COL_STEP_PX;
        let cols = ((width_px / col_step).ceil() as usize).max(32);
        let t_init = viewport.x_to_time_ps(0.0, width_px);
        let after_init = transitions
            .partition_point_time_from(start_idx, t_init, true)
            .min(end_idx);
        let mut cur_idx = after_init.saturating_sub(1).max(start_idx);
        let mut fill_run: Option<(f32, f32, f32)> = None;
        let mut bar_run: Option<(f32, f32, f32, f32)> = None;

        let flush_fill_run = |run: &mut Option<(f32, f32, f32)>, out: &mut CachedWaveformRow| {
            if let Some((fx0, fx1, fy)) = run.take()
                && y_bot > fy
            {
                out.push_fill(
                    Bounds::new(
                        point(px(origin_x + fx0), px(fy)),
                        size(px(fx1 - fx0), px(y_bot - fy)),
                    ),
                    color.alpha(0.12),
                );
            }
        };
        let flush_bar_run = |run: &mut Option<(f32, f32, f32, f32)>,
                             out: &mut CachedWaveformRow| {
            if let Some((bx0, bx1, btop, bbot)) = run.take() {
                let span = (bbot - btop).max(0.0);
                let alpha = if span > 2.5 { 0.82 } else { 1.0 };
                out.push_fill(
                    Bounds::new(
                        point(px(origin_x + bx0), px(btop - half_w)),
                        size(px((bx1 - bx0).max(line_w)), px(span + line_w)),
                    ),
                    color.alpha(alpha),
                );
            }
        };

        for col in 0..cols {
            let x0 = col as f32 * col_step;
            let x1 = ((col + 1) as f32 * col_step).min(width_px);
            if x1 <= x0 {
                break;
            }
            let t1 = viewport.x_to_time_ps(x1, width_px);
            let col_end = transitions
                .partition_point_time_from(cur_idx + 1, t1, false)
                .min(end_idx)
                .max((cur_idx + 1).min(end_idx));

            let (col_min, col_max, col_first, col_last, any_invalid) =
                summarize_analog_column(transitions, cur_idx, col_end, signed);
            if col_end < end_idx && transitions.time_at(col_end) == Some(t1) {
                cur_idx = col_end;
            } else {
                cur_idx = col_end.saturating_sub(1).max(start_idx);
            }

            if any_invalid {
                flush_fill_run(&mut fill_run, out);
                flush_bar_run(&mut bar_run, out);
                out.push_fill(
                    Bounds::new(
                        point(px(origin_x + x0), px(y_top)),
                        size(px(x1 - x0), px(y_bot - y_top)),
                    ),
                    theme.danger.alpha(0.24),
                );
                prev_y = None;
                continue;
            }
            let (Some(v_min), Some(v_max), Some(v_first), Some(v_last)) =
                (col_min, col_max, col_first, col_last)
            else {
                flush_fill_run(&mut fill_run, out);
                flush_bar_run(&mut bar_run, out);
                prev_y = None;
                continue;
            };
            let y_top_val = normalize_y(v_max, min_v, max_v, y_top, y_bot);
            let y_bot_val = normalize_y(v_min, min_v, max_v, y_top, y_bot);
            let y_first = normalize_y(v_first, min_v, max_v, y_top, y_bot);
            let y_last = normalize_y(v_last, min_v, max_v, y_top, y_bot);

            // Coalesce adjacent fill quads with near-identical top height.
            match &mut fill_run {
                Some((_, fx1, fy)) if (*fy - y_top_val).abs() < 0.75 => {
                    *fx1 = x1;
                }
                _ => {
                    flush_fill_run(&mut fill_run, out);
                    fill_run = Some((x0, x1, y_top_val));
                }
            }

            // Include previous column's trailing y to connect steps seamlessly without extra quads.
            let bar_top = prev_y.map_or(y_top_val, |py| y_top_val.min(py.min(y_first)));
            let bar_bot = prev_y.map_or(y_bot_val, |py| y_bot_val.max(py.max(y_first)));
            match &mut bar_run {
                Some((_, bx1, btop, bbot))
                    if (*btop - bar_top).abs() < 0.75 && (*bbot - bar_bot).abs() < 0.75 =>
                {
                    *bx1 = x1;
                }
                _ => {
                    flush_bar_run(&mut bar_run, out);
                    bar_run = Some((x0, x1, bar_top, bar_bot));
                }
            }

            prev_y = Some(y_last);
        }
        flush_fill_run(&mut fill_run, out);
        flush_bar_run(&mut bar_run, out);
    }
}

fn summarize_analog_column(
    transitions: &WaveTransitions,
    start_idx: usize,
    end_idx: usize,
    signed: bool,
) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>, bool) {
    let Some(summary) = transitions.summarize_index_range(start_idx, end_idx) else {
        return (None, None, None, None, false);
    };
    let Some((min_v, max_v)) = summary.numeric_range(signed) else {
        return (None, None, None, None, summary.has_invalid_numeric);
    };
    let first_v = transitions.to_f64_at(start_idx, signed).or(Some(min_v));
    let last_v = transitions
        .to_f64_at(end_idx.saturating_sub(1), signed)
        .or(Some(max_v));
    (
        Some(min_v),
        Some(max_v),
        first_v,
        last_v,
        summary.has_invalid_numeric,
    )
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
    use alchitry_waveform::{
        BitState, SignalRole, SignalValueKind, Transition, ValueRadix, WaveSignal, WaveTransitions,
    };
    use gpui_kit::{PathBuilder, rgb};

    use super::{
        CachedWaveformRow, RowCacheSlotKey, RowCacheViewportSig, WaveformTimeWindow,
        advance_dense_burst, elide_monospace, hsla_bits, push_hex_capsule, radix_key,
        segment_x_span, snap_to_nearest_edge, summarize_analog_column,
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
        let transitions = WaveTransitions::from_vec(slice);
        let end_idx = transitions.len();
        let vp = WaveformTimeWindow {
            start_time_ps: 0,
            end_time_ps: 10_000,
            view_start_ps: 0.0,
            view_end_ps: 10_000.0,
            cursor_ps: None,
            ref_cursor_ps: None,
            hover_ps: None,
        };
        let width_px = 100.0;

        let (_, initial_end_x) = segment_x_span(&transitions, 0, end_idx, vp, width_px);
        let (next_idx, band_end) =
            advance_dense_burst(&transitions, 1, end_idx, initial_end_x, 5.0, vp, width_px);
        assert_eq!(next_idx, 10, "should stop at the wide segment index");
        let (wide_x0, _) = segment_x_span(&transitions, 10, end_idx, vp, width_px);
        assert!(
            band_end <= wide_x0 + 1e-4,
            "dense band end ({band_end}) must not overlap wide segment start ({wide_x0})"
        );
    }

    #[test]
    fn summarize_analog_column_preserves_narrow_spikes_and_invalid_states() {
        let transitions = WaveTransitions::from_vec(vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::bits("00000000"),
            },
            Transition {
                time_ps: 1,
                value: SignalValueKind::bits("11111111"),
            },
            Transition {
                time_ps: 2,
                value: SignalValueKind::bits("00000000"),
            },
        ]);
        let (min_v, max_v, first_v, last_v, any_invalid) =
            summarize_analog_column(&transitions, 0, transitions.len(), false);
        assert_eq!(min_v, Some(0.0));
        assert_eq!(max_v, Some(255.0));
        assert_eq!(first_v, Some(0.0));
        assert_eq!(last_v, Some(0.0));
        assert!(!any_invalid);

        let with_x = WaveTransitions::from_vec(vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::bits("00000001"),
            },
            Transition {
                time_ps: 1,
                value: SignalValueKind::bits("0000xxxx"),
            },
        ]);
        let (_, _, _, _, any_invalid_x) = summarize_analog_column(&with_x, 0, with_x.len(), false);
        assert!(any_invalid_x);
    }

    #[test]
    fn snap_to_nearest_edge_skips_phantom_sibling_edges_on_bit_slice() {
        // Parent 16-bit struct changes low byte every 100ps, while high byte only changes at t = 0 and t = 800ps.
        let parent = WaveTransitions::from_vec(vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::from_u64(0x0100, 16),
            },
            Transition {
                time_ps: 400,
                value: SignalValueKind::from_u64(0x01FF, 16), // only low byte changed!
            },
            Transition {
                time_ps: 800,
                value: SignalValueKind::from_u64(0x02FF, 16), // high byte changed
            },
        ]);
        let hi_sig = WaveSignal {
            id: "s.hi".to_owned(),
            name: "hi".to_owned(),
            full_path: "top.s.hi".to_owned(),
            bits: 8,
            signed: false,
            role: SignalRole::Internal,
            is_clock: false,
            default_radix: ValueRadix::Hex,
            transitions: parent.slice_bits(16, 8, 8),
            children: Vec::new(),
        };
        let vp = WaveformTimeWindow {
            start_time_ps: 0,
            end_time_ps: 1_000,
            view_start_ps: 0.0,
            view_end_ps: 1_000.0,
            cursor_ps: None,
            ref_cursor_ps: None,
            hover_ps: None,
        };
        // Clicking right at t = 400ps (x = 400 on 1000px canvas) must NOT snap to sibling's t = 400 edge.
        assert_eq!(
            snap_to_nearest_edge(&hi_sig, None, vp, 400.0, 1_000.0, 7.0),
            None
        );
        // Clicking near real edge t = 800ps (x = 803) snaps cleanly to 800ps.
        assert_eq!(
            snap_to_nearest_edge(&hi_sig, None, vp, 803.0, 1_000.0, 7.0),
            Some(800)
        );
    }

    #[test]
    fn row_cache_matches_hit_translates_quad_rows_and_guards_hex_path_rows() {
        let parent = WaveTransitions::from_vec(vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::from_u64(0x1234, 16),
            },
            Transition {
                time_ps: 100,
                value: SignalValueKind::from_u64(0x5678, 16),
            },
        ]);
        let lo = parent.slice_bits(16, 0, 8);
        let hi = parent.slice_bits(16, 8, 8);
        let sig = RowCacheViewportSig {
            transitions_len: 2,
            transitions_first_ps: 0,
            transitions_last_ps: 100,
            analog_range_bits: None,
            view_start_bits: 0.0_f64.to_bits(),
            view_end_bits: 100.0_f64.to_bits(),
            end_time_ps: 100,
            origin_x_bits: 0.0_f32.to_bits(),
            width_bits: 500.0_f32.to_bits(),
            row_h_bits: 26.0_f32.to_bits(),
        };

        // Quad-only row hits even at a different origin_y (vertical scroll translation),
        // and rejects sibling slice `hi` even though both share the same parent Arc.
        let quad_row = CachedWaveformRow::new(&lo, None, sig, 100.0);
        assert!(quad_row.matches_hit(&lo, None, sig, 100.0));
        assert!(quad_row.matches_hit(&lo, None, sig, 230.0));
        assert!(!quad_row.matches_hit(&hi, None, sig, 100.0));

        // Resize (width change) or horizontal pan invalidates via RowCacheViewportSig.
        let mut resized_sig = sig;
        resized_sig.width_bits = 640.0_f32.to_bits();
        assert!(!quad_row.matches_hit(&lo, None, resized_sig, 100.0));
        let mut panned_sig = sig;
        panned_sig.view_start_bits = 10.0_f64.to_bits();
        assert!(!quad_row.matches_hit(&lo, None, panned_sig, 100.0));

        // Radix or theme color changes produce distinct RowCacheSlotKey entries.
        let base_slot = RowCacheSlotKey {
            transitions_key: lo.cache_key(),
            bit_index: None,
            is_clock: false,
            bits: 8,
            radix_key: radix_key(ValueRadix::Hex),
            signed: false,
            enum_table_ptr: 0,
            color_bits: hsla_bits(rgb(0x4488ff).into()),
            danger_bits: hsla_bits(rgb(0xff4444).into()),
            warning_bits: hsla_bits(rgb(0xffaa00).into()),
            fg_bits: hsla_bits(rgb(0xffffff).into()),
            font_family_hash: 42,
        };
        let mut dec_slot = base_slot;
        dec_slot.radix_key = radix_key(ValueRadix::UnsignedDec);
        assert_ne!(base_slot, dec_slot);
        let mut light_theme_slot = base_slot;
        light_theme_slot.fg_bits = hsla_bits(rgb(0x111111).into());
        assert_ne!(base_slot, light_theme_slot);
        let mut sibling_slot = base_slot;
        sibling_slot.transitions_key = hi.cache_key();
        assert_ne!(base_slot, sibling_slot);

        // Row with baked hex capsule path hits at the same origin_y and rebuilds when origin_y changes.
        let mut hex_row = CachedWaveformRow::new(&lo, None, sig, 100.0);
        let mut builder = PathBuilder::fill();
        push_hex_capsule(&mut builder, 10.0, 90.0, 4.0, 104.0, 113.0, 122.0, true);
        hex_row
            .paths
            .push((builder.build().unwrap(), rgb(0x4488ff).into()));
        assert!(hex_row.matches_hit(&lo, None, sig, 100.0));
        assert!(!hex_row.matches_hit(&lo, None, sig, 126.0));
    }
}
