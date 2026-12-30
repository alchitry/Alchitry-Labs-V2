//! Shared waveform and real-time time-series graphing primitives used by both
//! the simulation waveform viewer and the Register Interface live plotter.

use std::{cell::RefCell, collections::HashMap};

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

/// Paints a step-wise analog waveform trace (used for simulation analog signals).
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_analog_step_segments(
    origin_x: f32,
    y_top: f32,
    y_bot: f32,
    min_v: f64,
    max_v: f64,
    segments: impl IntoIterator<Item = (f32, f32, Option<f64>)>,
    color: Hsla,
    invalid_color: Hsla,
    window: &mut Window,
) {
    let mut stroke = PathBuilder::stroke(px(1.5));
    let mut has_stroke = false;
    let mut prev_y: Option<f32> = None;

    for (x0, x1, value) in segments {
        if x1 <= x0 {
            continue;
        }
        let Some(val) = value else {
            window.paint_quad(fill(
                Bounds::new(
                    point(px(origin_x + x0), px(y_top)),
                    size(px(x1 - x0), px(y_bot - y_top)),
                ),
                invalid_color.alpha(0.24),
            ));
            prev_y = None;
            continue;
        };
        let y = normalize_y(val, min_v, max_v, y_top, y_bot);

        // Subtle fill under analog step curve
        if y_bot > y {
            window.paint_quad(fill(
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

    if has_stroke && let Ok(path) = stroke.build() {
        window.paint_path(path, color);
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
        for &(x, val) in &points[1..] {
            let y = normalize_y(val, min_v, max_v, y_top, y_bot);
            area.line_to(point(px(origin_x + x), px(y)));
        }
        let (last_x, _) = points[points.len() - 1];
        area.line_to(point(px(origin_x + last_x), px(y_bot)));
        area.close();
        area.build().ok()
    } else {
        None
    };

    let mut stroke = PathBuilder::stroke(px(stroke_width));
    for (idx, &(x, val)) in points.iter().enumerate() {
        let y = normalize_y(val, min_v, max_v, y_top, y_bot);
        let pt = point(px(origin_x + x), px(y));
        if idx == 0 {
            stroke.move_to(pt);
        } else {
            stroke.line_to(pt);
        }
    }
    let stroke_path = stroke.build().ok();
    (fill_path, stroke_path)
}

#[cfg(test)]
mod tests {
    use super::{normalize_y, pick_nice_step, pick_tick_step_ps};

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
}
