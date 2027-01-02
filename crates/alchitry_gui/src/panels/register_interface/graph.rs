//! Linked real-time register plotter built on the shared simulation waveform
//! graphing primitives (`crate::ui::waveform_graph`).

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui_kit::{component::ActiveTheme, *};

use crate::ui::waveform_graph::{
    DragPanInteraction, build_analog_polyline_paths, drive_drag_momentum, normalize_y,
    paint_time_ruler, paint_vertical_marker, pick_nice_step, shape_cached_label,
};

use super::number::{Radix, format_value, raw_to_f64};

const GRAPH_RULER_HEIGHT_PX: f32 = 20.0;
const GRAPH_VERTICAL_PAD_PX: f32 = 12.0;
const MAX_POINTS_PER_SERIES: usize = 250_000;
const MAX_CACHED_GRAPHS: usize = 32;
const GRAPH_CHUNK_SIZE: usize = 16;

#[derive(Clone, Copy, Debug)]
struct GraphChunkSummary {
    min_signed_rel: u16,
    max_signed_rel: u16,
    min_signed_raw: i32,
    max_signed_raw: i32,
    min_unsigned_rel: u16,
    max_unsigned_rel: u16,
    min_unsigned_raw: i32,
    max_unsigned_raw: i32,
}

impl GraphChunkSummary {
    #[inline]
    fn from_first(raw: i32) -> Self {
        Self {
            min_signed_rel: 0,
            max_signed_rel: 0,
            min_signed_raw: raw,
            max_signed_raw: raw,
            min_unsigned_rel: 0,
            max_unsigned_rel: 0,
            min_unsigned_raw: raw,
            max_unsigned_raw: raw,
        }
    }

    #[inline]
    fn update(&mut self, rel: u16, raw: i32) {
        if raw < self.min_signed_raw {
            self.min_signed_raw = raw;
            self.min_signed_rel = rel;
        }
        if raw > self.max_signed_raw {
            self.max_signed_raw = raw;
            self.max_signed_rel = rel;
        }
        if (raw as u32) < (self.min_unsigned_raw as u32) {
            self.min_unsigned_raw = raw;
            self.min_unsigned_rel = rel;
        }
        if (raw as u32) > (self.max_unsigned_raw as u32) {
            self.max_unsigned_raw = raw;
            self.max_unsigned_rel = rel;
        }
    }

    #[inline]
    fn min_entry(&self, signed: bool) -> (usize, i32) {
        if signed {
            (usize::from(self.min_signed_rel), self.min_signed_raw)
        } else {
            (usize::from(self.min_unsigned_rel), self.min_unsigned_raw)
        }
    }

    #[inline]
    fn max_entry(&self, signed: bool) -> (usize, i32) {
        if signed {
            (usize::from(self.max_signed_rel), self.max_signed_raw)
        } else {
            (usize::from(self.max_unsigned_rel), self.max_unsigned_raw)
        }
    }
}

#[inline]
fn raw_lt(a: i32, b: i32, signed: bool) -> bool {
    if signed {
        a < b
    } else {
        (a as u32) < (b as u32)
    }
}

#[inline]
fn raw_gt(a: i32, b: i32, signed: bool) -> bool {
    if signed {
        a > b
    } else {
        (a as u32) > (b as u32)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GraphPathCacheKey {
    points_len: usize,
    first_time_bits: u64,
    last_time_bits: u64,
    last_raw: i32,
    x_offset_bits: u64,
    x_scale_bits: u64,
    origin_x_bits: u32,
    y_top_bits: u32,
    y_bot_bits: u32,
    width_bits: u32,
    fractional_bits: u32,
    signed: bool,
}

#[derive(Clone)]
struct CachedGraphPaths {
    key: GraphPathCacheKey,
    single_point: Option<(f32, f64)>,
    fill_path: Option<Path>,
    stroke_path: Option<Path>,
    min_v: f64,
    max_v: f64,
    min_raw: Option<i32>,
    max_raw: Option<i32>,
}

thread_local! {
    static GRAPH_PATH_CACHE: RefCell<HashMap<(usize, u32), CachedGraphPaths>> =
        RefCell::new(HashMap::new());
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GraphPoint {
    pub(crate) time_s: f64,
    pub(crate) raw_value: i32,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RealtimeGraphData {
    points: Vec<GraphPoint>,
    /// Fixed-size (`GRAPH_CHUNK_SIZE`) min/max summaries aligned with `points`
    /// so zoomed-out range scans and downsampling skip entire chunks in O(1).
    chunks: Vec<GraphChunkSummary>,
}

impl RealtimeGraphData {
    pub(crate) fn push(&mut self, time_s: f64, raw_value: i32) {
        if self.points.len() >= MAX_POINTS_PER_SERIES {
            let trim_chunks = (MAX_POINTS_PER_SERIES / 10) / GRAPH_CHUNK_SIZE;
            let trim = trim_chunks * GRAPH_CHUNK_SIZE;
            self.points.drain(..trim);
            self.chunks.drain(..trim_chunks);
        }
        let idx = self.points.len();
        self.points.push(GraphPoint { time_s, raw_value });
        let rel = (idx % GRAPH_CHUNK_SIZE) as u16;
        if rel == 0 {
            self.chunks.push(GraphChunkSummary::from_first(raw_value));
        } else if let Some(chunk) = self.chunks.last_mut() {
            chunk.update(rel, raw_value);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.points.clear();
        self.chunks.clear();
    }

    fn visible_raw_extrema(&self, first_idx: usize, last_idx: usize, signed: bool) -> (i32, i32) {
        let first_raw = self.points[first_idx].raw_value;
        let mut min_raw = first_raw;
        let mut max_raw = first_raw;
        let mut idx = first_idx;
        let end = last_idx + 1;
        while idx < end {
            if idx.is_multiple_of(GRAPH_CHUNK_SIZE) && idx + GRAPH_CHUNK_SIZE <= end {
                let chunk = &self.chunks[idx / GRAPH_CHUNK_SIZE];
                let (_, cmin) = chunk.min_entry(signed);
                let (_, cmax) = chunk.max_entry(signed);
                if raw_lt(cmin, min_raw, signed) {
                    min_raw = cmin;
                }
                if raw_gt(cmax, max_raw, signed) {
                    max_raw = cmax;
                }
                idx += GRAPH_CHUNK_SIZE;
            } else {
                let raw = self.points[idx].raw_value;
                if raw_lt(raw, min_raw, signed) {
                    min_raw = raw;
                }
                if raw_gt(raw, max_raw, signed) {
                    max_raw = raw;
                }
                idx += 1;
            }
        }
        (min_raw, max_raw)
    }

    pub(crate) fn points(&self) -> &[GraphPoint] {
        &self.points
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Returns the index of the first point with `time_s >= x`, or `points.len()`.
    pub(crate) fn index_at_or_after(&self, x: f64) -> usize {
        self.points.partition_point(|point| point.time_s < x)
    }

    /// Returns the index of the point nearest to `x`, or `None` if empty.
    pub(crate) fn nearest_index(&self, x: f64) -> Option<usize> {
        if self.points.is_empty() {
            return None;
        }
        let after = self.index_at_or_after(x);
        if after == 0 {
            return Some(0);
        }
        if after >= self.points.len() {
            return Some(self.points.len() - 1);
        }
        let before = after - 1;
        if (x - self.points[before].time_s) <= (self.points[after].time_s - x) {
            Some(before)
        } else {
            Some(after)
        }
    }
}

/// Shared horizontal pan/zoom and hover cursor state linking all visible register graphs.
#[derive(Debug)]
pub(crate) struct GraphLinkState {
    pub(crate) x_offset: f64,
    pub(crate) x_scale: f64,
    pub(crate) cursor_x: Option<f32>,
    pub(crate) hovered_address: Option<u32>,
    pub(crate) dragging: bool,
    pub(crate) following_end: bool,
    pub(crate) viewport_width: f32,
    min_x_scale: f64,
    max_x_scale: f64,
    data_ranges: HashMap<u32, (f64, f64)>,
}

impl Default for GraphLinkState {
    fn default() -> Self {
        Self {
            x_offset: 0.0,
            x_scale: 100.0,
            cursor_x: None,
            hovered_address: None,
            dragging: false,
            following_end: true,
            viewport_width: 0.0,
            min_x_scale: 0.001,
            max_x_scale: 100_000.0,
            data_ranges: HashMap::new(),
        }
    }
}

impl GraphLinkState {
    fn min_data_x(&self) -> f64 {
        self.data_ranges
            .values()
            .map(|(min_x, _)| *min_x)
            .fold(f64::INFINITY, f64::min)
            .pipe_finite_or(0.0)
    }

    fn max_data_x(&self) -> f64 {
        self.data_ranges
            .values()
            .map(|(_, max_x)| *max_x)
            .fold(f64::NEG_INFINITY, f64::max)
            .pipe_finite_or(0.0)
    }

    fn min_offset(&self) -> f64 {
        self.min_data_x()
    }

    fn max_offset(&self) -> f64 {
        let visible_span = f64::from(self.viewport_width.max(1.0)) / self.x_scale;
        (self.max_data_x() - visible_span).max(self.min_offset())
    }

    fn clamp_offset(&self, offset: f64) -> f64 {
        offset.clamp(self.min_offset(), self.max_offset())
    }

    fn update_following(&mut self) {
        self.following_end = self.x_offset >= self.max_offset() - 1e-6;
    }

    pub(crate) fn update_data_range(
        &mut self,
        address: u32,
        min_x: f64,
        max_x: f64,
        viewport_width_px: f32,
    ) {
        self.data_ranges.insert(address, (min_x, max_x));
        self.viewport_width = viewport_width_px;
        self.x_offset = if self.following_end && !self.dragging {
            self.max_offset()
        } else {
            self.clamp_offset(self.x_offset)
        };
    }

    pub(crate) fn remove_data_range(&mut self, address: u32) {
        self.data_ranges.remove(&address);
        self.x_offset = self.clamp_offset(self.x_offset);
    }

    pub(crate) fn clear(&mut self) {
        self.data_ranges.clear();
        self.x_offset = 0.0;
        self.cursor_x = None;
        self.hovered_address = None;
        self.following_end = true;
    }

    pub(crate) fn follow_latest(&mut self) {
        self.following_end = true;
        self.x_offset = self.max_offset();
    }

    pub(crate) fn to_graph_x(&self, screen_x: f32) -> f64 {
        f64::from(screen_x) / self.x_scale + self.x_offset
    }

    pub(crate) fn cursor_graph_x(&self) -> Option<f64> {
        self.cursor_x.map(|x| self.to_graph_x(x))
    }

    pub(crate) fn scroll_by_px(&mut self, delta_px: f32) -> bool {
        let before = self.x_offset;
        self.x_offset = self.clamp_offset(self.x_offset + f64::from(delta_px) / self.x_scale);
        self.update_following();
        (self.x_offset - before).abs() > 1e-9
    }

    pub(crate) fn zoom_by(&mut self, factor: f64, center_x: f32) {
        let new_scale = (self.x_scale * factor).clamp(self.min_x_scale, self.max_x_scale);
        let graph_x = self.to_graph_x(center_x);
        self.x_scale = new_scale;
        self.x_offset = self.clamp_offset(graph_x - f64::from(center_x) / new_scale);
        self.update_following();
    }
}

trait FiniteOr {
    fn pipe_finite_or(self, fallback: f64) -> f64;
}

impl FiniteOr for f64 {
    fn pipe_finite_or(self, fallback: f64) -> f64 {
        if self.is_finite() { self } else { fallback }
    }
}

pub(crate) fn format_time_seconds(seconds: f64) -> String {
    let abs = seconds.abs();
    if abs < 1e-6 {
        "0s".to_owned()
    } else if abs < 1.0 {
        format!("{:.0}ms", seconds * 1_000.0)
    } else if abs < 10.0 {
        format!("{seconds:.2}s")
    } else if abs < 100.0 {
        format!("{seconds:.1}s")
    } else {
        format!("{seconds:.0}s")
    }
}

pub(crate) type GraphChangeCallback = Rc<dyn Fn(&mut App)>;
pub(crate) type GraphScrollCallback = Rc<dyn Fn(f32, &mut App) -> bool>;

#[derive(Clone)]
pub(crate) struct RealtimeGraphCanvas {
    pub(crate) id: ElementId,
    pub(crate) address: u32,
    pub(crate) interactive: bool,
    pub(crate) data: Rc<RefCell<RealtimeGraphData>>,
    pub(crate) link: Rc<RefCell<GraphLinkState>>,
    pub(crate) interaction: Rc<RefCell<DragPanInteraction>>,
    pub(crate) radix: Radix,
    pub(crate) signed: bool,
    pub(crate) fractional_bits: u32,
    pub(crate) on_change: GraphChangeCallback,
    pub(crate) on_scroll_y: GraphScrollCallback,
}

impl Element for RealtimeGraphCanvas {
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
        if width_px <= 2.0 || height_px <= GRAPH_RULER_HEIGHT_PX + 4.0 {
            return;
        }

        let data = self.data.borrow();
        let points = data.points();
        {
            let mut link = self.link.borrow_mut();
            if let (Some(first), Some(last)) = (points.first(), points.last()) {
                link.update_data_range(self.address, first.time_s, last.time_s, width_px);
            } else {
                link.viewport_width = width_px;
                link.remove_data_range(self.address);
            }
        }

        // Skip all ruler, gridline, chunk-scan, path-tessellation, and label work
        // for graphs currently scrolled outside the visible viewport mask.
        if !bounds.intersects(&window.content_mask().bounds) {
            // Keep mouse listeners active if this graph owns an in-progress drag that
            // scrolled itself out of the viewport, so pointer moves and release still complete.
            if self.interactive
                && self
                    .interaction
                    .borrow()
                    .is_dragging_owner(u64::from(self.address))
            {
                drop(data);
                self.register_mouse_handlers(bounds, hitbox, window);
            }
            return;
        }

        let (bg, muted, border, primary, foreground, popover, is_dark, mono_font) = {
            let t = cx.theme();
            (
                t.background,
                t.muted,
                t.border,
                t.primary,
                t.foreground,
                t.popover,
                t.is_dark(),
                font(t.mono_font_family.clone()),
            )
        };
        let muted_fg = cx.theme().muted_foreground;
        let ruler_bounds = Bounds::new(
            bounds.origin,
            size(bounds.size.width, px(GRAPH_RULER_HEIGHT_PX)),
        );
        let plot_bounds = Bounds::new(
            point(bounds.origin.x, bounds.origin.y + px(GRAPH_RULER_HEIGHT_PX)),
            size(
                bounds.size.width,
                px((height_px - GRAPH_RULER_HEIGHT_PX).max(0.0)),
            ),
        );

        // Background & ruler chrome matching WaveformCanvas
        window.paint_quad(fill(bounds, bg));
        window.paint_quad(fill(ruler_bounds, muted.alpha(0.32)));
        window.paint_quad(fill(
            Bounds::new(
                point(
                    bounds.origin.x,
                    bounds.origin.y + px(GRAPH_RULER_HEIGHT_PX - 1.0),
                ),
                size(bounds.size.width, px(1.0)),
            ),
            border.alpha(0.6),
        ));

        let (x_offset, x_scale, cursor_x, cursor_graph_x) = {
            let link = self.link.borrow();
            (
                link.x_offset,
                link.x_scale,
                link.cursor_x,
                link.cursor_graph_x(),
            )
        };
        let visible_span = f64::from(width_px) / x_scale;
        let view_end = x_offset + visible_span;

        // Paint shared time ruler
        window.with_content_mask(
            Some(ContentMask {
                bounds: ruler_bounds,
            }),
            |window| {
                let step = pick_nice_step(visible_span, width_px, 110.0);
                paint_time_ruler(
                    ruler_bounds,
                    x_offset,
                    view_end,
                    step,
                    GRAPH_RULER_HEIGHT_PX,
                    true,
                    &mono_font,
                    muted_fg,
                    border,
                    format_time_seconds,
                    window,
                    cx,
                );
            },
        );

        let origin_x = f32::from(plot_bounds.origin.x);
        let y_top = f32::from(plot_bounds.origin.y) + GRAPH_VERTICAL_PAD_PX;
        let y_bot =
            f32::from(plot_bounds.origin.y + plot_bounds.size.height) - GRAPH_VERTICAL_PAD_PX;

        // Subtle horizontal reference gridlines
        window.with_content_mask(
            Some(ContentMask {
                bounds: plot_bounds,
            }),
            |window| {
                let y_mid = (y_top + y_bot) * 0.5;
                for y in [y_top, y_mid, y_bot] {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(plot_bounds.origin.x, px(y)),
                            size(plot_bounds.size.width, px(1.0)),
                        ),
                        border.alpha(0.25),
                    ));
                }
            },
        );

        if !data.is_empty() && y_bot > y_top {
            let first_idx = data.index_at_or_after(x_offset).saturating_sub(1);
            let last_idx = data
                .index_at_or_after(view_end)
                .min(points.len().saturating_sub(1));

            if last_idx >= first_idx {
                let first_pt = points[first_idx];
                let last_pt = points[last_idx];
                let cache_key = GraphPathCacheKey {
                    points_len: last_idx - first_idx + 1,
                    first_time_bits: first_pt.time_s.to_bits(),
                    last_time_bits: last_pt.time_s.to_bits(),
                    last_raw: last_pt.raw_value,
                    x_offset_bits: x_offset.to_bits(),
                    x_scale_bits: x_scale.to_bits(),
                    origin_x_bits: origin_x.to_bits(),
                    y_top_bits: y_top.to_bits(),
                    y_bot_bits: y_bot.to_bits(),
                    width_bits: width_px.to_bits(),
                    fractional_bits: self.fractional_bits,
                    signed: self.signed,
                };

                let cache_slot = (Rc::as_ptr(&self.data) as usize, self.address);
                let cached = GRAPH_PATH_CACHE.with(|cache| {
                    let map = cache.borrow();
                    map.get(&cache_slot)
                        .filter(|entry| entry.key == cache_key)
                        .cloned()
                });

                let entry = if let Some(hit) = cached {
                    hit
                } else {
                    let visible_len = last_idx - first_idx + 1;
                    let (min_raw_val, max_raw_val) =
                        data.visible_raw_extrema(first_idx, last_idx, self.signed);
                    let min_v = raw_to_f64(min_raw_val, self.fractional_bits, self.signed);
                    let max_v = raw_to_f64(max_raw_val, self.fractional_bits, self.signed);
                    let min_raw = Some(min_raw_val);
                    let max_raw = Some(max_raw_val);

                    // When thousands of samples project onto the same screen columns,
                    // collapse into 2px chronological min/max envelope buckets using
                    // integer-only comparisons + 16-point chunk skipping so path
                    // tessellation stays bounded and scanning 15k-250k points is O(width).
                    let max_direct_points = (width_px.ceil() as usize).max(128);
                    let y_span_v = (max_v - min_v).abs();
                    let y_height_px = f64::from((y_bot - y_top).max(1.0));
                    let flat_bucket_eps_v = if y_span_v > f64::EPSILON {
                        (0.75 / y_height_px) * y_span_v
                    } else {
                        0.0
                    };
                    let screen_points = if visible_len <= max_direct_points {
                        let mut out = Vec::with_capacity(visible_len);
                        for pt in &points[first_idx..=last_idx] {
                            let y_val = raw_to_f64(pt.raw_value, self.fractional_bits, self.signed);
                            let sx = ((pt.time_s - x_offset) * x_scale) as f32;
                            out.push((sx, y_val));
                        }
                        out
                    } else {
                        let bucket_px = 2.0_f64;
                        let bucket_dt = bucket_px / x_scale;
                        let signed = self.signed;
                        let frac_bits = self.fractional_bits;
                        let mut out = Vec::with_capacity((width_px.ceil() as usize).max(128));
                        let mut idx = first_idx;
                        let end = last_idx + 1;

                        while idx < end {
                            let start_t = points[idx].time_s;
                            let bucket_idx = ((start_t - x_offset) / bucket_dt).floor();
                            let bucket_end_t = x_offset + (bucket_idx + 1.0) * bucket_dt;

                            let mut b_min_idx = idx;
                            let mut b_min_raw = points[idx].raw_value;
                            let mut b_max_idx = idx;
                            let mut b_max_raw = b_min_raw;
                            idx += 1;

                            while idx < end && points[idx].time_s < bucket_end_t {
                                if idx.is_multiple_of(GRAPH_CHUNK_SIZE)
                                    && idx + GRAPH_CHUNK_SIZE <= end
                                    && points[idx + GRAPH_CHUNK_SIZE - 1].time_s < bucket_end_t
                                {
                                    let chunk = &data.chunks[idx / GRAPH_CHUNK_SIZE];
                                    let (cmin_rel, cmin_raw) = chunk.min_entry(signed);
                                    let (cmax_rel, cmax_raw) = chunk.max_entry(signed);
                                    if raw_lt(cmin_raw, b_min_raw, signed) {
                                        b_min_raw = cmin_raw;
                                        b_min_idx = idx + cmin_rel;
                                    }
                                    if raw_gt(cmax_raw, b_max_raw, signed) {
                                        b_max_raw = cmax_raw;
                                        b_max_idx = idx + cmax_rel;
                                    }
                                    idx += GRAPH_CHUNK_SIZE;
                                } else {
                                    let raw = points[idx].raw_value;
                                    if raw_lt(raw, b_min_raw, signed) {
                                        b_min_raw = raw;
                                        b_min_idx = idx;
                                    }
                                    if raw_gt(raw, b_max_raw, signed) {
                                        b_max_raw = raw;
                                        b_max_idx = idx;
                                    }
                                    idx += 1;
                                }
                            }

                            let min_y = raw_to_f64(b_min_raw, frac_bits, signed);
                            let max_y = raw_to_f64(b_max_raw, frac_bits, signed);
                            if b_min_idx == b_max_idx || (max_y - min_y) <= flat_bucket_eps_v {
                                let sx = ((points[b_min_idx].time_s - x_offset) * x_scale) as f32;
                                out.push((sx, (min_y + max_y) * 0.5));
                            } else if b_min_idx < b_max_idx {
                                let min_sx =
                                    ((points[b_min_idx].time_s - x_offset) * x_scale) as f32;
                                let max_sx =
                                    ((points[b_max_idx].time_s - x_offset) * x_scale) as f32;
                                out.push((min_sx, min_y));
                                out.push((max_sx, max_y));
                            } else {
                                let max_sx =
                                    ((points[b_max_idx].time_s - x_offset) * x_scale) as f32;
                                let min_sx =
                                    ((points[b_min_idx].time_s - x_offset) * x_scale) as f32;
                                out.push((max_sx, max_y));
                                out.push((min_sx, min_y));
                            }
                        }
                        out
                    };

                    let (single_point, fill_path, stroke_path) = if screen_points.len() == 1 {
                        (Some(screen_points[0]), None, None)
                    } else {
                        let (fp, sp) = build_analog_polyline_paths(
                            origin_x,
                            y_top,
                            y_bot,
                            min_v,
                            max_v,
                            &screen_points,
                            1.8,
                            true,
                        );
                        (None, fp, sp)
                    };

                    let built = CachedGraphPaths {
                        key: cache_key,
                        single_point,
                        fill_path,
                        stroke_path,
                        min_v,
                        max_v,
                        min_raw,
                        max_raw,
                    };
                    GRAPH_PATH_CACHE.with(|cache| {
                        let mut map = cache.borrow_mut();
                        if map.len() >= MAX_CACHED_GRAPHS && !map.contains_key(&cache_slot) {
                            map.clear();
                        }
                        map.insert(cache_slot, built.clone());
                    });
                    built
                };

                let min_v = entry.min_v;
                let max_v = entry.max_v;
                let min_raw = entry.min_raw;
                let max_raw = entry.max_raw;

                window.with_content_mask(
                    Some(ContentMask {
                        bounds: plot_bounds,
                    }),
                    |window| {
                        if let Some((x, val)) = entry.single_point {
                            let y = normalize_y(val, min_v, max_v, y_top, y_bot);
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(px(origin_x + x - 3.0), px(y - 3.0)),
                                    size(px(6.0), px(6.0)),
                                ),
                                px(3.0),
                                primary,
                                px(0.0),
                                transparent_black(),
                                BorderStyle::Solid,
                            ));
                        } else {
                            if let Some(path) = entry.fill_path {
                                window.paint_path(path, primary.alpha(0.12));
                            }
                            if let Some(path) = entry.stroke_path {
                                window.paint_path(path, primary);
                            }
                        }

                        // Paint Y-axis min/max annotations in the left corner
                        let include_prefix = self.radix != Radix::Decimal;
                        if let Some(raw) = max_raw {
                            let text = format_value(
                                raw,
                                self.fractional_bits,
                                self.signed,
                                self.radix,
                                include_prefix,
                            );
                            paint_axis_label(
                                point(plot_bounds.origin.x + px(6.0), px(y_top - 6.0)),
                                &text,
                                &mono_font,
                                muted_fg,
                                bg.alpha(0.75),
                                window,
                                cx,
                            );
                        }
                        if let Some(raw) = min_raw
                            && (max_v - min_v).abs() > f64::EPSILON
                        {
                            let text = format_value(
                                raw,
                                self.fractional_bits,
                                self.signed,
                                self.radix,
                                include_prefix,
                            );
                            paint_axis_label(
                                point(plot_bounds.origin.x + px(6.0), px(y_bot - 10.0)),
                                &text,
                                &mono_font,
                                muted_fg,
                                bg.alpha(0.75),
                                window,
                                cx,
                            );
                        }
                    },
                );

                // Hover cursor line + nearest point dot + tooltip pill
                if let Some(cx_px) = cursor_x
                    && cx_px >= 0.0
                    && cx_px <= width_px
                {
                    let nearest = cursor_graph_x
                        .and_then(|gx| data.nearest_index(gx))
                        .map(|idx| points[idx]);
                    let time_label = cursor_graph_x.map(format_time_seconds);
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        paint_vertical_marker(
                            bounds,
                            cx_px,
                            foreground.alpha(0.75),
                            time_label.as_deref(),
                            &mono_font,
                            bg,
                            window,
                            cx,
                        );

                        if let Some(sample) = nearest {
                            let dot_x = ((sample.time_s - x_offset) * x_scale) as f32;
                            let val =
                                raw_to_f64(sample.raw_value, self.fractional_bits, self.signed);
                            let dot_y = normalize_y(val, min_v, max_v, y_top, y_bot);
                            if dot_x >= -4.0 && dot_x <= width_px + 4.0 {
                                window.paint_quad(quad(
                                    Bounds::new(
                                        point(px(origin_x + dot_x - 4.0), px(dot_y - 4.0)),
                                        size(px(8.0), px(8.0)),
                                    ),
                                    px(4.0),
                                    foreground,
                                    px(1.5),
                                    primary,
                                    BorderStyle::Solid,
                                ));
                            }

                            let formatted = format_value(
                                sample.raw_value,
                                self.fractional_bits,
                                self.signed,
                                self.radix,
                                self.radix != Radix::Decimal,
                            );
                            paint_cursor_value_pill(
                                plot_bounds,
                                cx_px,
                                dot_y,
                                &formatted,
                                &mono_font,
                                foreground,
                                popover,
                                border,
                                is_dark,
                                window,
                                cx,
                            );
                        }
                    });
                }
            }
        } else if let Some(cx_px) = cursor_x
            && cx_px >= 0.0
            && cx_px <= width_px
        {
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                paint_vertical_marker(
                    bounds,
                    cx_px,
                    foreground.alpha(0.45),
                    None,
                    &mono_font,
                    bg,
                    window,
                    cx,
                );
            });
        }

        drop(data);
        if self.interactive {
            let owner = u64::from(self.address);
            if self.interaction.borrow().is_dragging_owner(owner)
                && self.interaction.borrow().is_actively_dragging()
            {
                window.set_cursor_style(CursorStyle::ClosedHand, hitbox);
            }
            self.register_mouse_handlers(bounds, hitbox, window);
        }
    }
}

impl RealtimeGraphCanvas {
    fn register_mouse_handlers(
        &self,
        bounds: Bounds<Pixels>,
        hitbox: &Hitbox,
        window: &mut Window,
    ) {
        let width_px = f32::from(bounds.size.width);
        let owner = u64::from(self.address);

        // Scroll wheel: zoom centered on cursor X; Shift+wheel or horizontal wheel pans.
        {
            let link = self.link.clone();
            let interaction = self.interaction.clone();
            let on_change = self.on_change.clone();
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                    return;
                }
                interaction.borrow_mut().stop_momentum();
                let delta = event.delta.pixel_delta(px(20.0));
                let dx = f32::from(delta.x);
                let dy = f32::from(delta.y);
                let local_x = (f32::from(event.position.x - bounds.origin.x)).clamp(0.0, width_px);

                let mut link = link.borrow_mut();
                if event.modifiers.shift || dx.abs() > dy.abs() {
                    let pan = if dx.abs() > dy.abs() { -dx } else { -dy };
                    let _ = link.scroll_by_px(pan);
                    link.cursor_x = Some(local_x);
                } else if dy.abs() > 0.01 {
                    let factor = if dy > 0.0 { 1.18 } else { 1.0 / 1.18 };
                    link.zoom_by(factor, local_x);
                    link.cursor_x = Some(local_x);
                } else {
                    return;
                }
                drop(link);
                on_change(cx);
                cx.stop_propagation();
            });
        }

        // Mouse down: double-click re-pins to follow latest data; single click stops momentum and starts pan drag.
        {
            let link = self.link.clone();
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
                    interaction.borrow_mut().stop_momentum();
                    link.borrow_mut().follow_latest();
                    on_change(cx);
                    cx.stop_propagation();
                    return;
                }
                interaction.borrow_mut().begin_for(
                    owner,
                    f32::from(event.position.x),
                    f32::from(event.position.y),
                    cx.background_executor().now(),
                );
                link.borrow_mut().dragging = true;
                cx.stop_propagation();
            });
        }

        // Mouse move: pan both axes when dragging, otherwise update shared hover cursor.
        {
            let link = self.link.clone();
            let interaction = self.interaction.clone();
            let on_change = self.on_change.clone();
            let on_scroll_y = self.on_scroll_y.clone();
            let hitbox = hitbox.clone();
            let address = self.address;
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let local_x = f32::from(event.position.x - bounds.origin.x);
                if interaction.borrow().is_dragging_owner(owner) {
                    let was_active = interaction.borrow().is_actively_dragging();
                    let delta = interaction.borrow_mut().update(
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        cx.background_executor().now(),
                    );
                    let now_active = interaction.borrow().is_actively_dragging();
                    if let Some((dx, dy)) = delta {
                        if dx.abs() > 1e-4 {
                            let mut link = link.borrow_mut();
                            let _ = link.scroll_by_px(-dx);
                            link.cursor_x = Some(local_x.clamp(0.0, width_px));
                            link.hovered_address = Some(address);
                        }
                        let moved_y = dy.abs() > 1e-4 && on_scroll_y(dy, cx);
                        if (dx.abs() > 1e-4 || (!was_active && now_active)) && !moved_y {
                            on_change(cx);
                        }
                    } else if !was_active && now_active {
                        on_change(cx);
                    }
                    return;
                }

                if interaction.borrow().is_dragging() {
                    return;
                }

                if hitbox.is_hovered(window) {
                    let clamped = local_x.clamp(0.0, width_px);
                    let mut link = link.borrow_mut();
                    if link.cursor_x != Some(clamped) || link.hovered_address != Some(address) {
                        link.cursor_x = Some(clamped);
                        link.hovered_address = Some(address);
                        drop(link);
                        on_change(cx);
                    }
                } else {
                    let mut link = link.borrow_mut();
                    if !link.dragging && link.hovered_address == Some(address) {
                        link.cursor_x = None;
                        link.hovered_address = None;
                        drop(link);
                        on_change(cx);
                    }
                }
            });
        }

        // Mouse up: end drag pan and launch friction-decay momentum if flung.
        {
            let link = self.link.clone();
            let interaction = self.interaction.clone();
            let on_change = self.on_change.clone();
            let on_scroll_y = self.on_scroll_y.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                    return;
                }
                let Some(end) = interaction.borrow_mut().end_for(
                    owner,
                    cx.background_executor().now(),
                    !cx.reduce_motion(),
                ) else {
                    return;
                };
                link.borrow_mut().dragging = false;
                if end.was_drag && end.momentum_started {
                    let link_m = link.clone();
                    let on_change_m = on_change.clone();
                    let on_scroll_y_m = on_scroll_y.clone();
                    drive_drag_momentum(
                        interaction.clone(),
                        move |dx, dy, cx| {
                            let moved_x = dx.abs() > 1e-4 && link_m.borrow_mut().scroll_by_px(-dx);
                            let moved_y = dy.abs() > 1e-4 && on_scroll_y_m(dy, cx);
                            if moved_x && !moved_y {
                                on_change_m(cx);
                            }
                            (moved_x, moved_y)
                        },
                        window,
                    );
                }
                on_change(cx);
            });
        }
    }
}

fn paint_axis_label(
    origin: Point<Pixels>,
    text: &str,
    mono_font: &Font,
    color: Hsla,
    bg: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let shaped = shape_cached_label(text, px(10.0), mono_font, color, window);
    let pill = Bounds::new(
        point(origin.x - px(2.0), origin.y),
        size(shaped.width() + px(4.0), px(13.0)),
    );
    window.paint_quad(quad(
        pill,
        px(2.0),
        bg,
        px(0.0),
        transparent_black(),
        BorderStyle::Solid,
    ));
    let _ = shaped.paint(origin, px(12.0), TextAlign::Left, None, window, cx);
}

#[allow(clippy::too_many_arguments)]
fn paint_cursor_value_pill(
    plot_bounds: Bounds<Pixels>,
    cursor_x: f32,
    dot_y: f32,
    text: &str,
    mono_font: &Font,
    foreground: Hsla,
    popover: Hsla,
    border: Hsla,
    is_dark: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let shaped = shape_cached_label(text, px(11.0), mono_font, foreground, window);
    let pill_w = f32::from(shaped.width()) + 12.0;
    let pill_h = 20.0;
    let width_px = f32::from(plot_bounds.size.width);
    let top_y = f32::from(plot_bounds.origin.y);
    let bot_y = top_y + f32::from(plot_bounds.size.height);

    let local_x = if cursor_x + 10.0 + pill_w <= width_px - 4.0 {
        cursor_x + 10.0
    } else {
        (cursor_x - 10.0 - pill_w).max(4.0)
    };
    let pill_y = (dot_y - pill_h * 0.5).clamp(top_y + 2.0, (bot_y - pill_h - 2.0).max(top_y + 2.0));
    let pill_bounds = Bounds::new(
        point(plot_bounds.origin.x + px(local_x), px(pill_y)),
        size(px(pill_w), px(pill_h)),
    );
    window.paint_drop_shadows(
        pill_bounds,
        Corners::all(px(4.0)),
        &crate::ui::popup_shadow(is_dark),
    );
    window.paint_quad(quad(
        pill_bounds,
        px(4.0),
        popover.alpha(0.92),
        px(1.0),
        border,
        BorderStyle::Solid,
    ));
    let _ = shaped.paint(
        point(plot_bounds.origin.x + px(local_x + 6.0), px(pill_y + 3.5)),
        px(13.0),
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::{GraphLinkState, RealtimeGraphData, format_time_seconds};

    #[test]
    fn data_binary_search_finds_nearest_sample() {
        let mut data = RealtimeGraphData::default();
        assert_eq!(data.nearest_index(0.0), None);
        data.push(1.0, 10);
        data.push(2.0, 20);
        data.push(5.0, 50);

        assert_eq!(data.nearest_index(0.0), Some(0));
        assert_eq!(data.nearest_index(1.4), Some(0));
        assert_eq!(data.nearest_index(1.6), Some(1));
        assert_eq!(data.nearest_index(4.0), Some(2));
        assert_eq!(data.nearest_index(10.0), Some(2));
    }

    #[test]
    fn linked_graphs_follow_end_and_unpin_on_pan() {
        let mut link = GraphLinkState::default();
        // 100 px/s across 200 px => 2.0 s visible span
        link.update_data_range(0, 0.0, 10.0, 200.0);
        assert!(link.following_end);
        assert!((link.x_offset - 8.0).abs() < 1e-6);

        // Panning left unpins following_end
        link.scroll_by_px(-100.0);
        assert!(!link.following_end);
        assert!((link.x_offset - 7.0).abs() < 1e-6);

        // New data does not jump viewport while unpinned
        link.update_data_range(0, 0.0, 12.0, 200.0);
        assert!((link.x_offset - 7.0).abs() < 1e-6);

        // Double-click / follow_latest re-pins to newest data
        link.follow_latest();
        assert!(link.following_end);
        assert!((link.x_offset - 10.0).abs() < 1e-6);
    }

    #[test]
    fn zoom_by_preserves_anchor_dragging_suppresses_autoscroll_and_remove_clamps() {
        let mut link = GraphLinkState::default();
        link.update_data_range(0, 0.0, 20.0, 200.0);
        link.update_data_range(1, 0.0, 30.0, 200.0);
        assert!((link.x_offset - 28.0).abs() < 1e-6);

        // While dragging, incoming data does not auto-scroll even if following_end is true.
        link.dragging = true;
        link.update_data_range(1, 0.0, 40.0, 200.0);
        assert!((link.x_offset - 28.0).abs() < 1e-6);
        link.dragging = false;

        // zoom_by keeps the graph coordinate under center_x stationary.
        let anchor_px = 100.0;
        let before_graph_x = link.to_graph_x(anchor_px);
        link.zoom_by(2.0, anchor_px);
        assert!((link.x_scale - 200.0).abs() < 1e-6);
        assert!((link.to_graph_x(anchor_px) - before_graph_x).abs() < 1e-6);

        // Removing the wider data range clamps x_offset back into the remaining series' bounds.
        link.remove_data_range(1);
        assert!(link.x_offset <= 19.0 + 1e-6);
    }

    #[test]
    fn format_time_seconds_scales_units_across_magnitudes() {
        assert_eq!(format_time_seconds(0.0), "0s");
        assert_eq!(format_time_seconds(0.25), "250ms");
        assert_eq!(format_time_seconds(3.456), "3.46s");
        assert_eq!(format_time_seconds(42.34), "42.3s");
        assert_eq!(format_time_seconds(125.6), "126s");
    }

    #[test]
    fn chunk_summaries_match_exact_signed_and_unsigned_extrema() {
        let mut data = RealtimeGraphData::default();
        let values = [10, -50, 200, 0, -1, 42, 1000, -999];
        for i in 0..100 {
            let raw = values[i % values.len()] + (i as i32 * 3);
            data.push(i as f64 * 0.01, raw);
        }
        // Check a subrange that starts and ends mid-chunk and spans multiple full chunks.
        for &(first, last) in &[(0, 99), (5, 73), (16, 47), (17, 17)] {
            let (s_min, s_max) = data.visible_raw_extrema(first, last, true);
            let exp_s_min = data.points()[first..=last]
                .iter()
                .map(|p| p.raw_value)
                .min()
                .unwrap();
            let exp_s_max = data.points()[first..=last]
                .iter()
                .map(|p| p.raw_value)
                .max()
                .unwrap();
            assert_eq!((s_min, s_max), (exp_s_min, exp_s_max));

            let (u_min, u_max) = data.visible_raw_extrema(first, last, false);
            let exp_u_min = data.points()[first..=last]
                .iter()
                .map(|p| p.raw_value as u32)
                .min()
                .unwrap() as i32;
            let exp_u_max = data.points()[first..=last]
                .iter()
                .map(|p| p.raw_value as u32)
                .max()
                .unwrap() as i32;
            assert_eq!((u_min, u_max), (exp_u_min, exp_u_max));
        }
    }

    #[test]
    fn chunk_summaries_remain_aligned_after_series_trim() {
        let mut data = RealtimeGraphData::default();
        for i in 0..super::MAX_POINTS_PER_SERIES + 37 {
            let raw = if i == super::MAX_POINTS_PER_SERIES + 12 {
                -77_777
            } else if i == super::MAX_POINTS_PER_SERIES + 20 {
                88_888
            } else {
                (i as i32 % 500) - 250
            };
            data.push(i as f64 * 0.001, raw);
        }
        let last = data.points().len() - 1;
        assert_eq!(
            data.chunks.len(),
            data.points().len().div_ceil(super::GRAPH_CHUNK_SIZE)
        );
        let (min_s, max_s) = data.visible_raw_extrema(0, last, true);
        assert_eq!((min_s, max_s), (-77_777, 88_888));
        let tail_start = last - 50;
        let (tail_min, tail_max) = data.visible_raw_extrema(tail_start, last, true);
        assert_eq!((tail_min, tail_max), (-77_777, 88_888));
    }
}
