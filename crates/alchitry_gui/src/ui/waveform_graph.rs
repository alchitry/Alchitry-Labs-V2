//! Shared waveform and real-time time-series graphing primitives used by both
//! the simulation waveform viewer and the Register Interface live plotter.

use std::{cell::RefCell, collections::HashMap, ops::Range, rc::Rc};

use alchitry_waveform::{OverflowGap, TriggerMarker};
use gpui_kit::*;

const MAX_SHAPED_LABEL_CACHE_ENTRIES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LabelStyleKey {
    font_size_bits: u32,
    color_bits: [u32; 4],
}

/// Bounded foreground-thread cache of `ShapedLine`s (which wrap `Arc<LineLayout>`)
/// so waveform hover, pan, and zoom frames avoid re-shaping identical bus values
/// and ruler tick labels with HarfBuzz on every frame (zero allocation on hit).
#[derive(Default)]
struct ShapedLabelCache {
    by_family: HashMap<SharedString, HashMap<LabelStyleKey, HashMap<String, ShapedLine>>>,
    total_entries: usize,
}

impl ShapedLabelCache {
    fn shape_or_get(
        &mut self,
        text: &str,
        font_size: Pixels,
        label_font: &Font,
        color: Hsla,
        window: &Window,
    ) -> ShapedLine {
        let style_key = LabelStyleKey {
            font_size_bits: f32::from(font_size).to_bits(),
            color_bits: [
                color.h.to_bits(),
                color.s.to_bits(),
                color.l.to_bits(),
                color.a.to_bits(),
            ],
        };
        if let Some(by_style) = self.by_family.get(&label_font.family)
            && let Some(bucket) = by_style.get(&style_key)
            && let Some(cached) = bucket.get(text)
        {
            return cached.clone();
        }
        if self.total_entries >= MAX_SHAPED_LABEL_CACHE_ENTRIES {
            self.by_family.clear();
            self.total_entries = 0;
        }
        let owned = text.to_owned();
        let shared = SharedString::from(owned.clone());
        let run = TextRun {
            len: shared.len(),
            font: label_font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window
            .text_system()
            .shape_line(shared, font_size, &[run], None);
        self.by_family
            .entry(label_font.family.clone())
            .or_default()
            .entry(style_key)
            .or_default()
            .insert(owned, shaped.clone());
        self.total_entries += 1;
        shaped
    }
}

thread_local! {
    static WAVEFORM_LABEL_CACHE: RefCell<ShapedLabelCache> =
        RefCell::new(ShapedLabelCache::default());
}

/// Shapes a monospace waveform/graph label, reusing a bounded foreground-thread
/// `ShapedLine` cache across frames.
pub(crate) fn shape_cached_label(
    text: &str,
    font_size: Pixels,
    mono_font: &Font,
    color: Hsla,
    window: &Window,
) -> ShapedLine {
    WAVEFORM_LABEL_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .shape_or_get(text, font_size, mono_font, color, window)
    })
}

/// Shared horizontal drag-pan interaction state for time-series graph canvases.
#[derive(Default)]
pub(crate) struct DragPanInteraction {
    dragging: bool,
    drag_moved: bool,
    drag_start_x: f32,
    last_drag_x: f32,
}

impl DragPanInteraction {
    pub(crate) fn begin(&mut self, local_x: f32) {
        self.dragging = true;
        self.drag_moved = false;
        self.drag_start_x = local_x;
        self.last_drag_x = local_x;
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.dragging
    }

    /// Updates drag tracking and returns the pixel delta to pan if the pointer
    /// has moved past the click-vs-drag threshold.
    pub(crate) fn update(&mut self, local_x: f32) -> Option<f32> {
        if !self.dragging {
            return None;
        }
        let dx = local_x - self.last_drag_x;
        if (local_x - self.drag_start_x).abs() > 3.5 {
            self.drag_moved = true;
        }
        self.last_drag_x = local_x;
        if self.drag_moved && dx.abs() > 0.01 {
            Some(dx)
        } else {
            None
        }
    }

    /// Ends the drag gesture, returning `Some(was_drag)` if a drag was active.
    pub(crate) fn end(&mut self) -> Option<bool> {
        if !self.dragging {
            return None;
        }
        let was_drag = self.drag_moved;
        self.dragging = false;
        self.drag_moved = false;
        Some(was_drag)
    }
}

/// Picks a clean 1 / 2 / 5 × 10^n axis tick step for `visible_span` across `width_px`.
pub(crate) fn pick_nice_step(visible_span: f64, width_px: f32, target_spacing_px: f64) -> f64 {
    let desired_ticks = (f64::from(width_px) / target_spacing_px.max(1.0)).max(2.0);
    let raw_step = (visible_span.abs() / desired_ticks).max(1e-9);
    let exp = raw_step.log10().floor();
    let pow10 = 10.0_f64.powf(exp);
    let norm = raw_step / pow10;
    let nice = if norm <= 1.0 {
        1.0
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice * pow10
}

pub(crate) fn pick_tick_step_ps(visible_span_ps: f64, width_px: f32) -> u64 {
    pick_nice_step(visible_span_ps, width_px, 115.0)
        .round()
        .max(1.0) as u64
}

/// Maps a numeric value in `[min_v, max_v]` onto pixel Y coordinates in `[y_top, y_bot]`.
pub(crate) fn normalize_y(val: f64, min_v: f64, max_v: f64, y_top: f32, y_bot: f32) -> f32 {
    let span_v = (max_v - min_v).abs();
    let norm = if span_v < f64::EPSILON {
        0.5
    } else {
        ((val - min_v) / span_v).clamp(0.0, 1.0)
    };
    y_bot - (norm as f32) * (y_bot - y_top)
}

/// Paints a horizontal time ruler with major/minor ticks and formatted monospace labels.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_time_ruler<F>(
    bounds: Bounds<Pixels>,
    view_start: f64,
    view_end: f64,
    step: f64,
    ruler_height_px: f32,
    allow_minor: bool,
    mono_font: &Font,
    text_color: Hsla,
    tick_color: Hsla,
    format_tick: F,
    window: &mut Window,
    cx: &mut App,
) where
    F: Fn(f64) -> String,
{
    let width_px = f32::from(bounds.size.width);
    let span = (view_end - view_start).max(1e-9);
    if width_px <= 1.0 || step <= 0.0 || !step.is_finite() {
        return;
    }
    let to_x = |value: f64| ((value - view_start) / span * f64::from(width_px)) as f32;
    let first_tick = (view_start / step).floor() * step;
    let step_px = (step / span * f64::from(width_px)) as f32;
    let draw_minor = allow_minor && step_px >= 48.0;

    let mut t = first_tick;
    let mut guard = 0usize;
    while t <= view_end + step * 0.001 && guard < 200 {
        guard += 1;
        let x = to_x(t);
        if x >= -2.0 && x <= width_px + 2.0 {
            window.paint_quad(fill(
                Bounds::new(
                    point(
                        bounds.origin.x + px(x),
                        bounds.origin.y + px(ruler_height_px - 8.0),
                    ),
                    size(px(1.0), px(8.0)),
                ),
                tick_color,
            ));

            let label = format_tick(t);
            let shaped = shape_cached_label(&label, px(11.0), mono_font, text_color, window);
            let label_x = (x + 4.0).min(width_px - f32::from(shaped.width()) - 2.0);
            if label_x >= 0.0 {
                let _ = shaped.paint(
                    point(bounds.origin.x + px(label_x), bounds.origin.y + px(5.0)),
                    px(13.0),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        }

        if draw_minor {
            let minor_x = to_x(t + step * 0.5);
            if minor_x >= 0.0 && minor_x <= width_px {
                window.paint_quad(fill(
                    Bounds::new(
                        point(
                            bounds.origin.x + px(minor_x),
                            bounds.origin.y + px(ruler_height_px - 4.0),
                        ),
                        size(px(1.0), px(4.0)),
                    ),
                    tick_color.alpha(0.55),
                ));
            }
        }
        t += step;
    }
}

/// Paints a vertical cursor/event marker line with an optional rounded top label pill.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_vertical_marker(
    bounds: Bounds<Pixels>,
    x: f32,
    color: Hsla,
    pill_label: Option<&str>,
    mono_font: &Font,
    pill_text_color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let width_px = f32::from(bounds.size.width);
    window.paint_quad(fill(
        Bounds::new(
            point(bounds.origin.x + px(x), bounds.origin.y),
            size(px(1.5), bounds.size.height),
        ),
        color,
    ));
    if let Some(label) = pill_label {
        let shaped = shape_cached_label(label, px(10.5), mono_font, pill_text_color, window);
        let pill_w = f32::from(shaped.width()) + 8.0;
        let pill_h = 16.0;
        let pill_x = (x - pill_w * 0.5).clamp(2.0, (width_px - pill_w - 2.0).max(2.0));
        let pill_bounds = Bounds::new(
            point(bounds.origin.x + px(pill_x), bounds.origin.y + px(3.0)),
            size(px(pill_w), px(pill_h)),
        );
        window.paint_quad(quad(
            pill_bounds,
            px(3.0),
            color,
            px(0.0),
            transparent_black(),
            BorderStyle::Solid,
        ));
        let _ = shaped.paint(
            point(
                bounds.origin.x + px(pill_x + 4.0),
                bounds.origin.y + px(4.5),
            ),
            px(13.0),
            TextAlign::Left,
            None,
            window,
            cx,
        );
    }
}

/// Builds the filled area and stroke `Path`s for a continuous analog polyline
/// (`points.len() >= 2`) so callers can cache and replay `Path`s (O(1) `Arc` clone)
/// across hover/cursor frames when the data and viewport have not changed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_analog_polyline_paths(
    origin_x: f32,
    y_top: f32,
    y_bot: f32,
    min_v: f64,
    max_v: f64,
    points: &[(f32, f64)],
    stroke_width: f32,
    with_fill: bool,
) -> (Option<Path>, Option<Path>) {
    if points.len() < 2 {
        return (None, None);
    }

    let fill_path = if with_fill {
        let mut area = PathBuilder::fill();
        let (first_x, first_v) = points[0];
        let first_y = normalize_y(first_v, min_v, max_v, y_top, y_bot);
        area.move_to(point(px(origin_x + first_x), px(y_bot)));
        area.line_to(point(px(origin_x + first_x), px(first_y)));
        // For dense polylines, simplify the soft translucent area-fill silhouette
        // to >= 4px horizontal steps so GPUI's winding-number binner tessellates
        // ~4x fewer edges while staying visually indistinguishable under the stroke.
        let min_fill_dx = if points.len() > 160 { 4.0 } else { 0.0 };
        let mut last_fill_x = first_x;
        let last_idx = points.len() - 1;
        for (idx, &(x, val)) in points.iter().enumerate().skip(1) {
            if idx == last_idx || (x - last_fill_x) >= min_fill_dx {
                let y = normalize_y(val, min_v, max_v, y_top, y_bot);
                area.line_to(point(px(origin_x + x), px(y)));
                last_fill_x = x;
            }
        }
        let (last_x, _) = points[last_idx];
        area.line_to(point(px(origin_x + last_x), px(y_bot)));
        area.close();
        area.build().ok()
    } else {
        None
    };

    let mut stroke = PathBuilder::stroke(px(stroke_width));
    let (x0, v0) = points[0];
    let mut prev_emitted = (x0, normalize_y(v0, min_v, max_v, y_top, y_bot));
    stroke.move_to(point(px(origin_x + prev_emitted.0), px(prev_emitted.1)));
    let mut pending: Option<(f32, f32)> = None;
    for &(x, val) in &points[1..] {
        let y = normalize_y(val, min_v, max_v, y_top, y_bot);
        if let Some((px1, py1)) = pending {
            // Drop intermediate collinear points within 0.25 px vertical deviation
            // across short horizontal spans (<= 16 px) to reduce path-binner load
            // without visibly altering smooth curves or sharp spikes.
            let dx = x - prev_emitted.0;
            let is_collinear = if dx > 1e-4 && dx <= 16.0 {
                let t = (px1 - prev_emitted.0) / dx;
                let expected_y = prev_emitted.1 + (y - prev_emitted.1) * t;
                (py1 - expected_y).abs() <= 0.25
            } else if dx.abs() <= 1e-4 {
                (py1 - prev_emitted.1).abs() <= 0.25 && (y - prev_emitted.1).abs() <= 0.25
            } else {
                false
            };
            if !is_collinear {
                stroke.line_to(point(px(origin_x + px1), px(py1)));
                prev_emitted = (px1, py1);
            }
        }
        pending = Some((x, y));
    }
    if let Some((px_last, py_last)) = pending {
        stroke.line_to(point(px(origin_x + px_last), px(py_last)));
    }
    let stroke_path = stroke.build().ok();
    (fill_path, stroke_path)
}

/// Computes the half-open range of visible rows (`first..last`) for a scrollable
/// fixed-height row list, adding a 2-row overscan buffer and clamping to `total_rows`.
#[inline]
pub(crate) fn visible_row_range(
    scroll_y: f32,
    body_height_px: f32,
    row_height_px: f32,
    total_rows: usize,
) -> Range<usize> {
    if total_rows == 0 || row_height_px <= 0.0 || body_height_px <= 0.0 {
        return 0..0;
    }
    let first_visible = ((scroll_y / row_height_px).floor().max(0.0) as usize).min(total_rows);
    let visible_count = (body_height_px / row_height_px).ceil().max(0.0) as usize + 2;
    let last_visible = first_visible.saturating_add(visible_count).min(total_rows);
    first_visible..last_visible
}

/// Maps a canvas-local Y coordinate below `ruler_height_px` into a row index for
/// a scrollable fixed-height row list.
#[inline]
pub(crate) fn row_index_at_y(
    local_y: f32,
    ruler_height_px: f32,
    scroll_y: f32,
    row_height_px: f32,
) -> Option<usize> {
    if local_y < ruler_height_px || row_height_px <= 0.0 {
        return None;
    }
    let idx = ((local_y - ruler_height_px + scroll_y) / row_height_px).floor();
    (idx >= 0.0).then_some(idx as usize)
}

/// Paints the waveform canvas background, ruler header bar, and 1 px ruler separator,
/// returning `(ruler_bounds, body_bounds)`.
pub(crate) fn paint_waveform_canvas_chrome(
    bounds: Bounds<Pixels>,
    ruler_height_px: f32,
    background: Hsla,
    ruler_background: Hsla,
    border: Hsla,
    window: &mut Window,
) -> (Bounds<Pixels>, Bounds<Pixels>) {
    let height_px = f32::from(bounds.size.height);
    let ruler_bounds = Bounds::new(bounds.origin, size(bounds.size.width, px(ruler_height_px)));
    let body_bounds = Bounds::new(
        point(bounds.origin.x, bounds.origin.y + px(ruler_height_px)),
        size(
            bounds.size.width,
            px((height_px - ruler_height_px).max(0.0)),
        ),
    );
    window.paint_quad(fill(bounds, background));
    window.paint_quad(fill(ruler_bounds, ruler_background));
    window.paint_quad(fill(
        Bounds::new(
            point(bounds.origin.x, bounds.origin.y + px(ruler_height_px - 1.0)),
            size(bounds.size.width, px(1.0)),
        ),
        border,
    ));
    (ruler_bounds, body_bounds)
}

/// Paints a single waveform row's selection highlight or alternating zebra stripe
/// and an optional 1 px bottom divider line.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_waveform_row_backdrop(
    row_bounds: Bounds<Pixels>,
    selected: bool,
    row_idx: usize,
    selected_bg: Hsla,
    zebra_bg: Hsla,
    divider_color: Option<Hsla>,
    window: &mut Window,
) {
    if selected {
        window.paint_quad(fill(row_bounds, selected_bg));
    } else if row_idx % 2 == 1 {
        window.paint_quad(fill(row_bounds, zebra_bg));
    }
    if let Some(divider) = divider_color {
        window.paint_quad(fill(
            Bounds::new(
                point(
                    row_bounds.origin.x,
                    row_bounds.origin.y + row_bounds.size.height - px(1.0),
                ),
                size(row_bounds.size.width, px(1.0)),
            ),
            divider,
        ));
    }
}

/// Paints the shaded delta span band between primary cursor A and reference cursor B.
pub(crate) fn paint_delta_span_band(
    body_bounds: Bounds<Pixels>,
    x_a: f32,
    x_b: f32,
    color: Hsla,
    window: &mut Window,
) {
    let width_px = f32::from(body_bounds.size.width);
    let left = x_a.min(x_b).clamp(0.0, width_px);
    let right = x_a.max(x_b).clamp(0.0, width_px);
    if right > left {
        window.paint_quad(fill(
            Bounds::new(
                point(body_bounds.origin.x + px(left), body_bounds.origin.y),
                size(px(right - left), body_bounds.size.height),
            ),
            color,
        ));
    }
}

/// Theme colors used by [`paint_waveform_overlays`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct WaveformOverlayColors {
    pub(crate) background: Hsla,
    pub(crate) foreground: Hsla,
    pub(crate) primary: Hsla,
    pub(crate) info: Hsla,
    pub(crate) warning: Hsla,
    pub(crate) danger: Hsla,
}

/// Optional extra full-height marker painted in [`paint_waveform_overlays`]
/// (e.g., simulation failure timestamp `"FAIL"`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct WaveformOverlayMarker<'a> {
    pub(crate) time_ps: u64,
    pub(crate) label: &'a str,
    pub(crate) color: Hsla,
}

/// Full-height timeline overlay inputs shared by simulation and debugger waveform canvases.
pub(crate) struct WaveformOverlaySpec<'a> {
    pub(crate) ruler_height_px: f32,
    pub(crate) overflow_gaps: &'a [OverflowGap],
    pub(crate) trigger_marker: Option<&'a TriggerMarker>,
    pub(crate) extra_marker: Option<WaveformOverlayMarker<'a>>,
    pub(crate) hover_ps: Option<u64>,
    pub(crate) ref_cursor_ps: Option<u64>,
    pub(crate) cursor_ps: Option<u64>,
    pub(crate) colors: WaveformOverlayColors,
}

/// Paints clipped full-height waveform overlays in consistent z-order:
/// overflow gaps, trigger marker, optional extra marker, hover crosshair,
/// reference cursor B, and primary cursor A.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_waveform_overlays<X, F>(
    bounds: Bounds<Pixels>,
    spec: &WaveformOverlaySpec<'_>,
    mono_font: &Font,
    time_to_x: X,
    format_time: F,
    window: &mut Window,
    cx: &mut App,
) where
    X: Fn(f64) -> f32,
    F: Fn(u64) -> String,
{
    let width_px = f32::from(bounds.size.width);
    let height_px = f32::from(bounds.size.height);
    let body_h = (height_px - spec.ruler_height_px).max(0.0);
    let colors = spec.colors;

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        for gap in spec.overflow_gaps {
            let x0 = time_to_x(gap.start_time_ps as f64).clamp(0.0, width_px);
            let x1 = time_to_x(gap.end_time_ps as f64).clamp(0.0, width_px);
            if x1 > x0 {
                window.paint_quad(fill(
                    Bounds::new(
                        point(
                            bounds.origin.x + px(x0),
                            bounds.origin.y + px(spec.ruler_height_px),
                        ),
                        size(px((x1 - x0).max(2.0)), px(body_h)),
                    ),
                    colors.danger.alpha(0.14),
                ));
            }
        }

        if let Some(trig) = spec.trigger_marker {
            let x = time_to_x(trig.time_ps as f64);
            if x >= 0.0 && x <= width_px {
                let label = trig.label.as_deref().unwrap_or("TRIG");
                paint_vertical_marker(
                    bounds,
                    x,
                    colors.warning,
                    Some(label),
                    mono_font,
                    colors.background,
                    window,
                    cx,
                );
            }
        }

        if let Some(marker) = spec.extra_marker {
            let x = time_to_x(marker.time_ps as f64);
            if x >= 0.0 && x <= width_px {
                paint_vertical_marker(
                    bounds,
                    x,
                    marker.color,
                    Some(marker.label),
                    mono_font,
                    colors.background,
                    window,
                    cx,
                );
            }
        }

        if let Some(hover_ps) = spec.hover_ps {
            let x = time_to_x(hover_ps as f64);
            if x >= 0.0 && x <= width_px {
                window.paint_quad(fill(
                    Bounds::new(
                        point(
                            bounds.origin.x + px(x),
                            bounds.origin.y + px(spec.ruler_height_px),
                        ),
                        size(px(1.0), px(body_h)),
                    ),
                    colors.foreground.alpha(0.22),
                ));
            }
        }

        if let Some(ref_ps) = spec.ref_cursor_ps {
            let x = time_to_x(ref_ps as f64);
            if x >= 0.0 && x <= width_px {
                let label = format!("B {}", format_time(ref_ps));
                paint_vertical_marker(
                    bounds,
                    x,
                    colors.info,
                    Some(&label),
                    mono_font,
                    colors.background,
                    window,
                    cx,
                );
            }
        }

        if let Some(cursor_ps) = spec.cursor_ps {
            let x = time_to_x(cursor_ps as f64);
            if x >= 0.0 && x <= width_px {
                let label = format_time(cursor_ps);
                paint_vertical_marker(
                    bounds,
                    x,
                    colors.primary,
                    Some(&label),
                    mono_font,
                    colors.background,
                    window,
                    cx,
                );
            }
        }
    });
}

/// Click payload delivered by [`register_waveform_pointer_handlers`] on left mouse-up
/// when the pointer did not drag.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WaveformClickEvent {
    pub(crate) local_x: f32,
    pub(crate) row_idx: Option<usize>,
    pub(crate) shift: bool,
    pub(crate) width_px: f32,
}

pub(crate) type WaveformPanCallback = Rc<dyn Fn(f32, f32, &mut App)>;
pub(crate) type WaveformZoomCallback = Rc<dyn Fn(f64, f64, &mut App)>;
pub(crate) type WaveformFitCallback = Rc<dyn Fn(&mut App)>;
pub(crate) type WaveformHoverCallback = Rc<dyn Fn(Option<f32>, f32) -> bool>;
pub(crate) type WaveformClickCallback = Rc<dyn Fn(WaveformClickEvent, &mut App)>;
pub(crate) type WaveformScrollCallback = Rc<dyn Fn(f32, &mut App)>;
pub(crate) type WaveformChangeCallback = Rc<dyn Fn(&mut App)>;

/// Callback bundle consumed by [`register_waveform_pointer_handlers`] to wire
/// wheel zoom/pan, double-click fit, drag pan, hover crosshair, and click dispatch.
pub(crate) struct WaveformPointerHandlers {
    pub(crate) on_pan: WaveformPanCallback,
    pub(crate) on_zoom: WaveformZoomCallback,
    pub(crate) on_fit: WaveformFitCallback,
    pub(crate) on_hover_x: WaveformHoverCallback,
    pub(crate) on_click: WaveformClickCallback,
    pub(crate) on_scroll_y: WaveformScrollCallback,
    pub(crate) on_change: WaveformChangeCallback,
}

/// Registers the standard waveform canvas mouse interaction listeners:
/// - Scroll wheel: cursor-anchored zoom, Shift/horizontal pan, Alt vertical row scroll.
/// - Left mouse down: double-click fits duration, single-click begins drag-pan or click.
/// - Mouse move: updates drag-pan delta or live hover crosshair.
/// - Left mouse up: ends drag-pan or dispatches a single-click event.
#[allow(clippy::too_many_arguments)]
pub(crate) fn register_waveform_pointer_handlers(
    bounds: Bounds<Pixels>,
    hitbox: &Hitbox,
    interaction: Rc<RefCell<DragPanInteraction>>,
    ruler_height_px: f32,
    row_height_px: f32,
    scroll_y: f32,
    handlers: WaveformPointerHandlers,
    window: &mut Window,
) {
    let width_px = f32::from(bounds.size.width);

    // Scroll wheel: zoom around cursor, Shift/horizontal pans, Alt scrolls rows vertically.
    {
        let on_pan = handlers.on_pan.clone();
        let on_zoom = handlers.on_zoom.clone();
        let on_scroll_y = handlers.on_scroll_y.clone();
        let on_change = handlers.on_change.clone();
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
            if event.modifiers.shift || dx.abs() > dy.abs() {
                let pan_dx = if dx.abs() > dy.abs() { dx } else { dy };
                on_pan(pan_dx, width_px, cx);
            } else if dy.abs() > 0.01 {
                let anchor = f64::from(local_x / width_px.max(1.0));
                let factor = if dy > 0.0 { 0.82 } else { 1.22 };
                on_zoom(anchor, factor, cx);
            }
            on_change(cx);
            cx.stop_propagation();
        });
    }

    // Mouse down: double-click fits duration, single-click begins drag/cursor placement.
    {
        let on_fit = handlers.on_fit.clone();
        let on_change = handlers.on_change.clone();
        let interaction = interaction.clone();
        let hitbox = hitbox.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble
                || event.button != MouseButton::Left
                || !hitbox.is_hovered(window)
            {
                return;
            }
            if event.click_count >= 2 {
                on_fit(cx);
                on_change(cx);
                cx.stop_propagation();
                return;
            }
            let local_x = f32::from(event.position.x - bounds.origin.x);
            interaction.borrow_mut().begin(local_x);
            cx.stop_propagation();
        });
    }

    // Mouse move: pan while dragging, or update live hover timestamp.
    {
        let on_pan = handlers.on_pan.clone();
        let on_hover_x = handlers.on_hover_x.clone();
        let on_change = handlers.on_change.clone();
        let interaction = interaction.clone();
        let hitbox = hitbox.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let local_x = f32::from(event.position.x - bounds.origin.x);
            if interaction.borrow().is_dragging() {
                if let Some(dx) = interaction.borrow_mut().update(local_x) {
                    on_pan(dx, width_px, cx);
                    on_change(cx);
                }
                return;
            }

            let hovered_x = hitbox
                .is_hovered(window)
                .then(|| local_x.clamp(0.0, width_px));
            if on_hover_x(hovered_x, width_px) {
                on_change(cx);
            }
        });
    }

    // Mouse up: commit single click or finish drag-pan.
    {
        let on_click = handlers.on_click;
        let interaction = interaction.clone();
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
            let row_idx = row_index_at_y(local_y, ruler_height_px, scroll_y, row_height_px);
            on_click(
                WaveformClickEvent {
                    local_x,
                    row_idx,
                    shift: event.modifiers.shift,
                    width_px,
                },
                cx,
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{
        normalize_y, pick_nice_step, pick_tick_step_ps, row_index_at_y, visible_row_range,
    };

    #[test]
    fn picks_clean_1_2_5_steps() {
        assert_eq!(pick_tick_step_ps(100_000.0, 600.0), 20_000);
        assert_eq!(pick_tick_step_ps(50_000.0, 600.0), 10_000);
        assert_eq!(pick_tick_step_ps(10_000.0, 600.0), 2_000);
        assert!((pick_nice_step(5.0, 500.0, 100.0) - 1.0).abs() < 1e-9);
        assert!((pick_nice_step(1.0, 500.0, 100.0) - 0.2).abs() < 1e-9);
    }

    #[test]
    fn normalizes_y_within_bounds_and_centers_flat_ranges() {
        assert!((normalize_y(0.0, 0.0, 100.0, 10.0, 110.0) - 110.0).abs() < 1e-4);
        assert!((normalize_y(100.0, 0.0, 100.0, 10.0, 110.0) - 10.0).abs() < 1e-4);
        assert!((normalize_y(50.0, 0.0, 100.0, 10.0, 110.0) - 60.0).abs() < 1e-4);
        assert!((normalize_y(42.0, 42.0, 42.0, 10.0, 110.0) - 60.0).abs() < 1e-4);
    }

    #[test]
    fn visible_row_range_and_hit_index_handle_scroll_and_bounds() {
        assert_eq!(visible_row_range(0.0, 200.0, 26.0, 0), 0..0);
        assert_eq!(visible_row_range(0.0, 0.0, 26.0, 50), 0..0);
        assert_eq!(visible_row_range(0.0, 200.0, 0.0, 50), 0..0);
        // 200 / 26 = 7.69 -> ceil = 8, + 2 overscan = 10
        assert_eq!(visible_row_range(0.0, 200.0, 26.0, 50), 0..10);
        // Scrolled down 65 px -> floor(65/26) = 2, 2..12
        assert_eq!(visible_row_range(65.0, 200.0, 26.0, 50), 2..12);
        // Clamped cleanly at total_rows
        assert_eq!(visible_row_range(65.0, 200.0, 26.0, 8), 2..8);
        assert_eq!(visible_row_range(500.0, 200.0, 26.0, 8), 8..8);

        // row_index_at_y ignores ruler area and negative/zero row height
        assert_eq!(row_index_at_y(20.0, 28.0, 0.0, 26.0), None);
        assert_eq!(row_index_at_y(28.0, 28.0, 0.0, 26.0), Some(0));
        assert_eq!(row_index_at_y(54.0, 28.0, 0.0, 26.0), Some(1));
        assert_eq!(row_index_at_y(28.0, 28.0, 52.0, 26.0), Some(2));
        assert_eq!(row_index_at_y(40.0, 28.0, 0.0, 0.0), None);
    }
}
