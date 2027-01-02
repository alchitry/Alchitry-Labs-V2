//! Shared waveform and real-time time-series graphing primitives used by both
//! the simulation waveform viewer and the Register Interface live plotter.

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use alchitry_waveform::{OverflowGap, TriggerMarker};
use gpui_kit::*;

const MAX_SHAPED_LABEL_CACHE_ENTRIES: usize = 1024;
const DRAG_THRESHOLD_PX: f32 = 3.5;
const VELOCITY_WINDOW: Duration = Duration::from_millis(90);
const VELOCITY_RECENCY_TAU_SECS: f64 = 0.035;
const FLING_PAUSE_CUTOFF_SECS: f64 = 0.080;
const MIN_FLING_SPEED_PX_PER_SEC: f64 = 45.0;
const MAX_FLING_SPEED_PX_PER_SEC: f64 = 6000.0;
const FLING_FRICTION_PER_SEC: f64 = 4.0;
const MOMENTUM_STOP_SPEED_PX_PER_SEC: f64 = 12.0;
const MAX_MOMENTUM_DT_SECS: f64 = 0.05;
const MAX_VELOCITY_SAMPLES: usize = 32;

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

#[derive(Clone, Copy, Debug)]
struct DragSample {
    at: Instant,
    x: f32,
    y: f32,
}

/// Outcome of releasing a drag-pan gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DragEndResult {
    /// True if the pointer moved beyond the click-vs-drag threshold.
    pub(crate) was_drag: bool,
    /// True if the release fling velocity initiated momentum coasting.
    pub(crate) momentum_started: bool,
}

/// Single frame step of exponential friction-decay momentum.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MomentumStep {
    /// Pointer-direction pixel delta `(dx, dy)` for this frame.
    pub(crate) delta: (f32, f32),
    /// Whether momentum should continue on subsequent frames.
    pub(crate) keep_going: bool,
}

/// Shared 2D click-and-drag pan and fling-momentum interaction state for
/// signal/waveform graph canvases.
///
/// Tracks pointer positions in window coordinates so dragging stays stable
/// even when the graph itself sits inside a scrolling container.
#[derive(Default)]
pub(crate) struct DragPanInteraction {
    dragging_owner: Option<u64>,
    drag_moved: bool,
    drag_start_x: f32,
    drag_start_y: f32,
    last_drag_x: f32,
    last_drag_y: f32,
    samples: VecDeque<DragSample>,
    velocity_x: f64,
    velocity_y: f64,
    momentum_active: bool,
    momentum_scheduled: bool,
    momentum_generation: u64,
    last_momentum_at: Option<Instant>,
    viewport_width_px: f32,
}

impl DragPanInteraction {
    pub(crate) fn set_viewport_width(&mut self, width_px: f32) {
        if width_px.is_finite() && width_px > 0.0 {
            self.viewport_width_px = width_px;
        }
    }

    pub(crate) fn viewport_width(&self) -> f32 {
        self.viewport_width_px
    }

    pub(crate) fn begin(&mut self, x: f32, y: f32, now: Instant) {
        self.begin_for(0, x, y, now);
    }

    pub(crate) fn begin_for(&mut self, owner: u64, x: f32, y: f32, now: Instant) {
        self.stop_momentum();
        self.dragging_owner = Some(owner);
        self.drag_moved = false;
        self.drag_start_x = x;
        self.drag_start_y = y;
        self.last_drag_x = x;
        self.last_drag_y = y;
        self.samples.clear();
        self.samples.push_back(DragSample { at: now, x, y });
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.dragging_owner.is_some()
    }

    pub(crate) fn is_dragging_owner(&self, owner: u64) -> bool {
        self.dragging_owner == Some(owner)
    }

    pub(crate) fn is_actively_dragging(&self) -> bool {
        self.dragging_owner.is_some() && self.drag_moved
    }

    pub(crate) fn momentum_generation(&self) -> u64 {
        self.momentum_generation
    }

    #[cfg(test)]
    pub(crate) fn is_momentum_active(&self) -> bool {
        self.momentum_active
    }

    pub(crate) fn stop_momentum(&mut self) {
        if self.momentum_active
            || self.momentum_scheduled
            || self.velocity_x != 0.0
            || self.velocity_y != 0.0
        {
            self.momentum_generation = self.momentum_generation.wrapping_add(1);
        }
        self.momentum_active = false;
        self.momentum_scheduled = false;
        self.velocity_x = 0.0;
        self.velocity_y = 0.0;
        self.last_momentum_at = None;
    }

    pub(crate) fn cancel(&mut self) {
        self.dragging_owner = None;
        self.drag_moved = false;
        self.samples.clear();
        self.stop_momentum();
    }

    pub(crate) fn cancel_owner(&mut self, owner: u64) -> bool {
        self.stop_momentum();
        if self.dragging_owner == Some(owner) {
            self.dragging_owner = None;
            self.drag_moved = false;
            self.samples.clear();
            true
        } else {
            false
        }
    }

    /// Updates 2D drag tracking and returns the `(dx, dy)` pixel delta to pan
    /// once the pointer has moved past the click-vs-drag threshold.
    pub(crate) fn update(&mut self, x: f32, y: f32, now: Instant) -> Option<(f32, f32)> {
        self.dragging_owner?;
        let dx = x - self.last_drag_x;
        let dy = y - self.last_drag_y;
        let dist_sq = (x - self.drag_start_x).powi(2) + (y - self.drag_start_y).powi(2);
        if dist_sq > DRAG_THRESHOLD_PX * DRAG_THRESHOLD_PX {
            self.drag_moved = true;
        }
        self.last_drag_x = x;
        self.last_drag_y = y;
        self.record_sample(x, y, now);
        if self.drag_moved && (dx.abs() > 0.01 || dy.abs() > 0.01) {
            Some((dx, dy))
        } else {
            None
        }
    }

    fn record_sample(&mut self, x: f32, y: f32, now: Instant) {
        if let Some(last) = self.samples.back_mut()
            && last.at == now
        {
            last.x = x;
            last.y = y;
        } else {
            if self.samples.len() >= MAX_VELOCITY_SAMPLES {
                self.samples.pop_front();
            }
            self.samples.push_back(DragSample { at: now, x, y });
        }
        while self.samples.len() > 2
            && now.saturating_duration_since(self.samples[1].at) > VELOCITY_WINDOW
        {
            self.samples.pop_front();
        }
    }

    fn estimate_release_velocity(&self, now: Instant) -> (f64, f64) {
        if self.samples.len() < 2 {
            return (0.0, 0.0);
        }
        let last = *self.samples.back().expect("samples.len() >= 2");
        let pause_secs = now.saturating_duration_since(last.at).as_secs_f64();
        if pause_secs > FLING_PAUSE_CUTOFF_SECS {
            return (0.0, 0.0);
        }

        let mut weighted_dx = 0.0_f64;
        let mut weighted_dy = 0.0_f64;
        let mut total_weight = 0.0_f64;
        for pair in self.samples.iter().zip(self.samples.iter().skip(1)) {
            let (prev, curr) = pair;
            let dt = curr.at.saturating_duration_since(prev.at).as_secs_f64();
            if dt <= 1e-5 {
                continue;
            }
            let age_at_end = last.at.saturating_duration_since(curr.at).as_secs_f64();
            let mid_age = age_at_end + 0.5 * dt;
            let recency = (-mid_age / VELOCITY_RECENCY_TAU_SECS).exp();
            weighted_dx += f64::from(curr.x - prev.x) * recency;
            weighted_dy += f64::from(curr.y - prev.y) * recency;
            total_weight += dt * recency;
        }
        if total_weight <= 1e-5 {
            return (0.0, 0.0);
        }

        let pause_attenuation = (-pause_secs / VELOCITY_RECENCY_TAU_SECS).exp();
        let mut vx = (weighted_dx / total_weight) * pause_attenuation;
        let mut vy = (weighted_dy / total_weight) * pause_attenuation;
        if !vx.is_finite() || !vy.is_finite() {
            return (0.0, 0.0);
        }
        let speed = vx.hypot(vy);
        if speed > MAX_FLING_SPEED_PX_PER_SEC {
            let scale = MAX_FLING_SPEED_PX_PER_SEC / speed;
            vx *= scale;
            vy *= scale;
        }
        (vx, vy)
    }

    /// Ends the drag gesture for the default owner, optionally starting
    /// friction-decay momentum if release velocity exceeds the fling threshold.
    pub(crate) fn end(&mut self, now: Instant, allow_momentum: bool) -> Option<DragEndResult> {
        self.end_for(0, now, allow_momentum)
    }

    /// Ends the drag gesture if currently owned by `owner`.
    pub(crate) fn end_for(
        &mut self,
        owner: u64,
        now: Instant,
        allow_momentum: bool,
    ) -> Option<DragEndResult> {
        if self.dragging_owner != Some(owner) {
            return None;
        }
        let was_drag = self.drag_moved;
        self.dragging_owner = None;
        self.drag_moved = false;

        let mut momentum_started = false;
        if was_drag && allow_momentum {
            let (vx, vy) = self.estimate_release_velocity(now);
            if vx.hypot(vy) >= MIN_FLING_SPEED_PX_PER_SEC {
                self.momentum_generation = self.momentum_generation.wrapping_add(1);
                self.velocity_x = vx;
                self.velocity_y = vy;
                self.momentum_active = true;
                self.momentum_scheduled = false;
                self.last_momentum_at = Some(now);
                momentum_started = true;
            }
        }
        self.samples.clear();
        Some(DragEndResult {
            was_drag,
            momentum_started,
        })
    }

    /// Advances friction-decay momentum to `now`, returning the frame's `(dx, dy)`
    /// pixel delta using the exact exponential integral over `dt`.
    pub(crate) fn step_momentum(&mut self, now: Instant) -> Option<MomentumStep> {
        if !self.momentum_active {
            return None;
        }
        let dt = self
            .last_momentum_at
            .map(|last| now.saturating_duration_since(last).as_secs_f64())
            .unwrap_or(0.0)
            .clamp(0.0, MAX_MOMENTUM_DT_SECS);
        self.last_momentum_at = Some(now);
        if dt <= 0.0 {
            return Some(MomentumStep {
                delta: (0.0, 0.0),
                keep_going: true,
            });
        }

        let decay = (-FLING_FRICTION_PER_SEC * dt).exp();
        let integral = (1.0 - decay) / FLING_FRICTION_PER_SEC;
        let dx = (self.velocity_x * integral) as f32;
        let dy = (self.velocity_y * integral) as f32;
        self.velocity_x *= decay;
        self.velocity_y *= decay;

        let speed = self.velocity_x.hypot(self.velocity_y);
        let keep_going = speed >= MOMENTUM_STOP_SPEED_PX_PER_SEC;
        if !keep_going {
            self.stop_momentum();
        }
        Some(MomentumStep {
            delta: (dx, dy),
            keep_going,
        })
    }

    fn zero_blocked_axes(&mut self, dx: f32, dy: f32, moved_x: bool, moved_y: bool) -> bool {
        if dx.abs() > 1e-4 && !moved_x {
            self.velocity_x = 0.0;
        }
        if dy.abs() > 1e-4 && !moved_y {
            self.velocity_y = 0.0;
        }
        if self.velocity_x.hypot(self.velocity_y) < MOMENTUM_STOP_SPEED_PX_PER_SEC {
            self.stop_momentum();
            false
        } else {
            self.momentum_active
        }
    }
}

/// Schedules frame-synced friction-decay momentum updates on `window` until
/// velocity decays below threshold, both axes hit scroll bounds, or momentum is cancelled.
///
/// `apply(dx, dy, cx)` receives pointer-direction pixel deltas (`+dx` pans content right,
/// `+dy` scrolls content down) and returns `(moved_x, moved_y)` so axes clamped at an edge
/// shed velocity cleanly without burning extra frames.
pub(crate) fn drive_drag_momentum<F>(
    interaction: Rc<RefCell<DragPanInteraction>>,
    apply: F,
    window: &Window,
) where
    F: Fn(f32, f32, &mut App) -> (bool, bool) + 'static,
{
    let generation = {
        let mut state = interaction.borrow_mut();
        if !state.momentum_active || state.momentum_scheduled {
            return;
        }
        state.momentum_scheduled = true;
        state.momentum_generation
    };

    schedule_momentum_frame(interaction, generation, Rc::new(apply), window);
}

fn schedule_momentum_frame<F>(
    interaction: Rc<RefCell<DragPanInteraction>>,
    generation: u64,
    apply: Rc<F>,
    window: &Window,
) where
    F: Fn(f32, f32, &mut App) -> (bool, bool) + 'static,
{
    window.on_next_frame(move |window, cx| {
        if cx.reduce_motion() {
            let mut state = interaction.borrow_mut();
            if state.momentum_generation == generation {
                state.stop_momentum();
            }
            return;
        }

        let now = cx.background_executor().now();
        let step = {
            let mut state = interaction.borrow_mut();
            if state.momentum_generation != generation {
                return;
            }
            state.momentum_scheduled = false;
            state.step_momentum(now)
        };
        let Some(step) = step else {
            return;
        };

        let (dx, dy) = step.delta;
        let mut keep_going = step.keep_going;
        if dx.abs() > 1e-4 || dy.abs() > 1e-4 {
            let (moved_x, moved_y) = apply(dx, dy, cx);
            let mut state = interaction.borrow_mut();
            if state.momentum_generation != generation {
                return;
            }
            if !state.zero_blocked_axes(dx, dy, moved_x, moved_y) {
                keep_going = false;
            }
        }

        if keep_going {
            let should_schedule = {
                let mut state = interaction.borrow_mut();
                if state.momentum_generation == generation
                    && state.momentum_active
                    && !state.momentum_scheduled
                {
                    state.momentum_scheduled = true;
                    true
                } else {
                    false
                }
            };
            if should_schedule {
                schedule_momentum_frame(interaction, generation, apply, window);
            }
        }
    });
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

/// Paints special background shading for hardware debugger dropped-data intervals
/// behind signal rows so resumed traces remain visually aligned and clearly separated.
pub(crate) fn paint_overflow_gap_backgrounds<X>(
    body_bounds: Bounds<Pixels>,
    gaps: &[OverflowGap],
    time_to_x: X,
    danger_color: Hsla,
    window: &mut Window,
) where
    X: Fn(f64) -> f32,
{
    if gaps.is_empty() {
        return;
    }
    let width_px = f32::from(body_bounds.size.width);
    if width_px <= 0.0 {
        return;
    }
    for gap in gaps {
        let raw_x0 = time_to_x(gap.start_time_ps as f64);
        let raw_x1 = time_to_x(gap.end_time_ps as f64);
        if raw_x1 <= 0.0 || raw_x0 >= width_px {
            continue;
        }
        let x0 = raw_x0.clamp(0.0, width_px);
        let x1 = raw_x1.clamp(0.0, width_px);
        let band_w = (x1 - x0).max(2.0);
        window.paint_quad(fill(
            Bounds::new(
                point(body_bounds.origin.x + px(x0), body_bounds.origin.y),
                size(px(band_w), body_bounds.size.height),
            ),
            danger_color.alpha(0.16),
        ));
    }
}

fn dropped_gap_label_candidates(dropped_cycles: u64) -> Vec<String> {
    let exact = dropped_cycles.to_string();
    let compact = if dropped_cycles >= 1_000_000_000 {
        Some(format!("{:.1}G", dropped_cycles as f64 / 1_000_000_000.0))
    } else if dropped_cycles >= 1_000_000 {
        Some(format!("{:.1}M", dropped_cycles as f64 / 1_000_000.0))
    } else if dropped_cycles >= 10_000 {
        Some(format!("{:.1}k", dropped_cycles as f64 / 1_000.0))
    } else {
        None
    };
    let mut labels = Vec::with_capacity(3);
    labels.push(format!("Dropped {exact} cyc"));
    if let Some(short) = compact {
        labels.push(format!("Dropped {short} cyc"));
        labels.push(format!("-{short} cyc"));
    } else {
        labels.push(format!("-{exact} cyc"));
    }
    labels
}

/// Paints clipped full-height waveform overlays in consistent z-order:
/// overflow gap boundary hairlines/badges, trigger marker, optional extra marker,
/// hover crosshair, reference cursor B, and primary cursor A.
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
        if width_px > 0.0 && body_h > 0.0 {
            for gap in spec.overflow_gaps {
                let raw_x0 = time_to_x(gap.start_time_ps as f64);
                let raw_x1 = time_to_x(gap.end_time_ps as f64);
                if raw_x1 <= 0.0 || raw_x0 >= width_px {
                    continue;
                }
                let x0 = raw_x0.clamp(0.0, width_px);
                let x1 = raw_x1.clamp(0.0, width_px);
                let vis_w = x1 - x0;

                if raw_x0 >= 0.0 && raw_x0 <= width_px {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(
                                bounds.origin.x + px(raw_x0),
                                bounds.origin.y + px(spec.ruler_height_px),
                            ),
                            size(px(1.0), px(body_h)),
                        ),
                        colors.danger.alpha(0.55),
                    ));
                }
                if raw_x1 >= 0.0 && raw_x1 <= width_px && vis_w >= 2.0 {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(
                                bounds.origin.x + px(raw_x1 - 1.0),
                                bounds.origin.y + px(spec.ruler_height_px),
                            ),
                            size(px(1.0), px(body_h)),
                        ),
                        colors.danger.alpha(0.55),
                    ));
                }

                if vis_w >= 46.0 {
                    let candidates = dropped_gap_label_candidates(gap.dropped_cycles);
                    let mut chosen = None;
                    for label in candidates {
                        let shaped =
                            shape_cached_label(&label, px(10.0), mono_font, colors.danger, window);
                        let pill_w = f32::from(shaped.width) + 10.0;
                        if pill_w + 4.0 <= vis_w {
                            chosen = Some((shaped, pill_w));
                            break;
                        }
                    }
                    if let Some((shaped, pill_w)) = chosen {
                        let pill_x = x0 + (vis_w - pill_w) * 0.5;
                        let pill_y = spec.ruler_height_px + 3.0;
                        window.paint_quad(fill(
                            Bounds::new(
                                point(bounds.origin.x + px(pill_x), bounds.origin.y + px(pill_y)),
                                size(px(pill_w), px(15.0)),
                            ),
                            colors.background.alpha(0.88),
                        ));
                        let _ = shaped.paint(
                            point(
                                bounds.origin.x + px(pill_x + 5.0),
                                bounds.origin.y + px(pill_y + 1.5),
                            ),
                            px(12.0),
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                }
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

pub(crate) type WaveformPanCallback = Rc<dyn Fn(f32, f32, &mut App) -> bool>;
pub(crate) type WaveformZoomCallback = Rc<dyn Fn(f64, f64, &mut App)>;
pub(crate) type WaveformFitCallback = Rc<dyn Fn(&mut App)>;
pub(crate) type WaveformHoverCallback = Rc<dyn Fn(Option<f32>, f32) -> bool>;
pub(crate) type WaveformClickCallback = Rc<dyn Fn(WaveformClickEvent, &mut App)>;
pub(crate) type WaveformScrollCallback = Rc<dyn Fn(f32, &mut App) -> bool>;
pub(crate) type WaveformChangeCallback = Rc<dyn Fn(&mut App)>;

/// Callback bundle consumed by [`register_waveform_pointer_handlers`] to wire
/// wheel zoom/pan, double-click fit, 2D drag pan with fling momentum, hover
/// crosshair, and click dispatch.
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
/// - Tracks live viewport width and sets `CursorStyle::ClosedHand` while dragging.
/// - Scroll wheel: stops momentum, cursor-anchored zoom, Shift/horizontal pan, Alt vertical scroll.
/// - Left mouse down: stops momentum, double-click fits duration, single-click begins 2D drag or click.
/// - Mouse move: updates 2D drag-pan delta or live hover crosshair.
/// - Left mouse up: ends drag-pan (with frame-synced fling momentum) or dispatches a click event.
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
    interaction.borrow_mut().set_viewport_width(width_px);
    if interaction.borrow().is_actively_dragging() {
        window.set_cursor_style(CursorStyle::ClosedHand, hitbox);
    }

    // Scroll wheel: zoom around cursor, Shift/horizontal pans, Alt scrolls rows vertically.
    {
        let on_pan = handlers.on_pan.clone();
        let on_zoom = handlers.on_zoom.clone();
        let on_scroll_y = handlers.on_scroll_y.clone();
        let on_change = handlers.on_change.clone();
        let interaction = interaction.clone();
        let hitbox = hitbox.clone();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                return;
            }
            interaction.borrow_mut().stop_momentum();
            let delta = event.delta.pixel_delta(px(20.0));
            let dx = f32::from(delta.x);
            let dy = f32::from(delta.y);

            if event.modifiers.alt {
                let _ = on_scroll_y(-dy, cx);
                cx.stop_propagation();
                return;
            }

            let local_x = (f32::from(event.position.x - bounds.origin.x)).clamp(0.0, width_px);
            if event.modifiers.shift || dx.abs() > dy.abs() {
                let pan_dx = if dx.abs() > dy.abs() { dx } else { dy };
                let _ = on_pan(pan_dx, width_px, cx);
            } else if dy.abs() > 0.01 {
                let anchor = f64::from(local_x / width_px.max(1.0));
                let factor = if dy > 0.0 { 0.82 } else { 1.22 };
                on_zoom(anchor, factor, cx);
            }
            on_change(cx);
            cx.stop_propagation();
        });
    }

    // Mouse down: double-click fits duration, single-click stops momentum and begins drag/cursor placement.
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
                interaction.borrow_mut().stop_momentum();
                on_fit(cx);
                on_change(cx);
                cx.stop_propagation();
                return;
            }
            interaction.borrow_mut().begin(
                f32::from(event.position.x),
                f32::from(event.position.y),
                cx.background_executor().now(),
            );
            cx.stop_propagation();
        });
    }

    // Mouse move: pan both axes while dragging, or update live hover timestamp.
    {
        let on_pan = handlers.on_pan.clone();
        let on_scroll_y = handlers.on_scroll_y.clone();
        let on_hover_x = handlers.on_hover_x.clone();
        let on_change = handlers.on_change.clone();
        let interaction = interaction.clone();
        let hitbox = hitbox.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            if interaction.borrow().is_dragging() {
                let was_active = interaction.borrow().is_actively_dragging();
                let delta = interaction.borrow_mut().update(
                    f32::from(event.position.x),
                    f32::from(event.position.y),
                    cx.background_executor().now(),
                );
                let now_active = interaction.borrow().is_actively_dragging();
                if let Some((dx, dy)) = delta {
                    let moved_x = dx.abs() > 1e-4 && on_pan(dx, width_px, cx);
                    let moved_y = dy.abs() > 1e-4 && on_scroll_y(-dy, cx);
                    if (moved_x || (!was_active && now_active)) && !moved_y {
                        on_change(cx);
                    }
                } else if !was_active && now_active {
                    on_change(cx);
                }
                return;
            }

            let local_x = f32::from(event.position.x - bounds.origin.x);
            let hovered_x = hitbox
                .is_hovered(window)
                .then(|| local_x.clamp(0.0, width_px));
            if on_hover_x(hovered_x, width_px) {
                on_change(cx);
            }
        });
    }

    // Mouse up: commit single click or finish drag-pan with fling momentum.
    {
        let on_click = handlers.on_click;
        let on_pan = handlers.on_pan;
        let on_scroll_y = handlers.on_scroll_y;
        let on_change = handlers.on_change;
        let interaction = interaction.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                return;
            }
            let Some(end) = interaction
                .borrow_mut()
                .end(cx.background_executor().now(), !cx.reduce_motion())
            else {
                return;
            };
            if end.was_drag {
                if end.momentum_started {
                    let interaction_m = interaction.clone();
                    let on_pan_m = on_pan.clone();
                    let on_scroll_y_m = on_scroll_y.clone();
                    let on_change_m = on_change.clone();
                    drive_drag_momentum(
                        interaction.clone(),
                        move |dx, dy, cx| {
                            let live_width = interaction_m.borrow().viewport_width();
                            let moved_x =
                                dx.abs() > 1e-4 && live_width > 0.0 && on_pan_m(dx, live_width, cx);
                            let moved_y = dy.abs() > 1e-4 && on_scroll_y_m(-dy, cx);
                            if moved_x && !moved_y {
                                on_change_m(cx);
                            }
                            (moved_x, moved_y)
                        },
                        window,
                    );
                }
                on_change(cx);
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
    use std::time::{Duration, Instant};

    use super::{
        DragEndResult, DragPanInteraction, FLING_FRICTION_PER_SEC, normalize_y, pick_nice_step,
        pick_tick_step_ps, row_index_at_y, visible_row_range,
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

    #[test]
    fn click_within_threshold_is_not_a_drag_and_vertical_drag_crosses_threshold() {
        let t0 = Instant::now();
        let mut drag = DragPanInteraction::default();

        // Small jitter within 3.5px threshold stays a click.
        drag.begin(100.0, 200.0, t0);
        assert_eq!(
            drag.update(102.0, 201.5, t0 + Duration::from_millis(16)),
            None
        );
        assert!(!drag.is_actively_dragging());
        assert_eq!(
            drag.end(t0 + Duration::from_millis(20), true),
            Some(DragEndResult {
                was_drag: false,
                momentum_started: false,
            })
        );

        // Pure vertical movement past 3.5px triggers a drag and returns vertical deltas.
        drag.begin(100.0, 200.0, t0);
        let delta = drag
            .update(100.0, 180.0, t0 + Duration::from_millis(16))
            .expect("vertical drag delta");
        assert!((delta.0).abs() < 1e-5);
        assert!((delta.1 - (-20.0)).abs() < 1e-5);
        assert!(drag.is_actively_dragging());
    }

    #[test]
    fn fling_momentum_decays_monotonically_and_matches_across_frame_rates() {
        let simulate = |frame_ms: u64| -> (f32, f32, usize) {
            let t0 = Instant::now();
            let mut drag = DragPanInteraction::default();
            drag.begin(200.0, 300.0, t0);
            // Constant velocity fling: +1000 px/s in X, -600 px/s in Y over 48 ms.
            drag.update(216.0, 290.4, t0 + Duration::from_millis(16));
            drag.update(232.0, 280.8, t0 + Duration::from_millis(32));
            drag.update(248.0, 271.2, t0 + Duration::from_millis(48));
            let end = drag
                .end(t0 + Duration::from_millis(48), true)
                .expect("drag ended");
            assert!(end.was_drag);
            assert!(end.momentum_started);
            assert!(drag.is_momentum_active());

            let mut now = t0 + Duration::from_millis(48);
            let mut total_dx = 0.0_f32;
            let mut total_dy = 0.0_f32;
            let mut prev_step_mag = f32::INFINITY;
            let mut frames = 0usize;
            while let Some(step) = {
                now += Duration::from_millis(frame_ms);
                drag.step_momentum(now)
            } {
                frames += 1;
                let mag = step.delta.0.hypot(step.delta.1);
                assert!(
                    mag < prev_step_mag,
                    "friction decay must decrease step magnitude every frame ({mag} >= {prev_step_mag})"
                );
                assert!(step.delta.0 > 0.0);
                assert!(step.delta.1 < 0.0);
                prev_step_mag = mag;
                total_dx += step.delta.0;
                total_dy += step.delta.1;
                if !step.keep_going {
                    break;
                }
                assert!(frames < 500, "momentum should settle cleanly");
            }
            assert!(!drag.is_momentum_active());
            (total_dx, total_dy, frames)
        };

        let (dx_60, dy_60, frames_60) = simulate(16);
        let (dx_120, dy_120, frames_120) = simulate(8);
        assert!(frames_60 > 5);
        assert!(frames_120 > frames_60);

        // Analytical total travel distance is approximately v0 / lambda (minus the small stop cutoff).
        let expected_dx = (1000.0 / FLING_FRICTION_PER_SEC) as f32;
        let expected_dy = (-600.0 / FLING_FRICTION_PER_SEC) as f32;
        assert!(
            (dx_60 - expected_dx).abs() < 6.0,
            "expected ~{expected_dx}px horizontal glide, got {dx_60}"
        );
        assert!(
            (dy_60 - expected_dy).abs() < 6.0,
            "expected ~{expected_dy}px vertical glide, got {dy_60}"
        );
        assert!(
            (dx_60 - dx_120).abs() < 2.5 && (dy_60 - dy_120).abs() < 2.5,
            "60Hz ({dx_60}, {dy_60}) and 120Hz ({dx_120}, {dy_120}) glide distances should match"
        );
    }

    #[test]
    fn pause_before_release_and_reduce_motion_suppress_momentum() {
        let t0 = Instant::now();
        let mut drag = DragPanInteraction::default();

        // Fast drag followed by a 100ms hold before release -> no fling.
        drag.begin(0.0, 0.0, t0);
        drag.update(40.0, 0.0, t0 + Duration::from_millis(16));
        drag.update(80.0, 0.0, t0 + Duration::from_millis(32));
        let paused_end = drag
            .end(t0 + Duration::from_millis(132), true)
            .expect("drag ended");
        assert!(paused_end.was_drag);
        assert!(!paused_end.momentum_started);
        assert!(!drag.is_momentum_active());

        // Fast drag with allow_momentum = false (reduced motion) -> no fling.
        drag.begin(0.0, 0.0, t0);
        drag.update(40.0, -40.0, t0 + Duration::from_millis(16));
        let reduced_end = drag
            .end(t0 + Duration::from_millis(16), false)
            .expect("drag ended");
        assert!(reduced_end.was_drag);
        assert!(!reduced_end.momentum_started);
        assert!(!drag.is_momentum_active());
    }

    #[test]
    fn blocked_axis_sheds_velocity_while_free_axis_continues_and_owners_stay_isolated() {
        let t0 = Instant::now();
        let mut drag = DragPanInteraction::default();

        drag.begin_for(7, 0.0, 0.0, t0);
        assert!(drag.is_dragging_owner(7));
        assert!(!drag.is_dragging_owner(9));
        // Wrong owner cannot end owner 7's drag.
        assert_eq!(drag.end_for(9, t0 + Duration::from_millis(16), true), None);

        drag.update(32.0, -32.0, t0 + Duration::from_millis(16));
        let end = drag
            .end_for(7, t0 + Duration::from_millis(16), true)
            .expect("owner 7 ended");
        assert!(end.momentum_started);

        // Simulate X hitting boundary while Y is still free to scroll.
        let step1 = drag
            .step_momentum(t0 + Duration::from_millis(32))
            .expect("step 1");
        assert!(drag.zero_blocked_axes(step1.delta.0, step1.delta.1, false, true));
        let step2 = drag
            .step_momentum(t0 + Duration::from_millis(48))
            .expect("step 2");
        assert!(step2.delta.0.abs() < 1e-6);
        assert!(step2.delta.1 < -1.0);

        // Once Y also hits boundary, momentum terminates immediately.
        assert!(!drag.zero_blocked_axes(step2.delta.0, step2.delta.1, false, false));
        assert!(!drag.is_momentum_active());
    }
}
