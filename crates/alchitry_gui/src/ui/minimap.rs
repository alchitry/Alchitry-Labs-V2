use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    ops::Range,
    rc::Rc,
    sync::Arc,
};

use gpui_kit::{
    AnyElement, App, Bounds, Corners, DispatchPhase, Element, ElementId, Entity, GlobalElementId,
    Hitbox, HitboxBehavior, Hsla, InspectorElementId, IntoElement, LayoutId, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, RenderImage, Rgba, ScrollEvent, Styled, Window,
    base::{
        Scrollbar, ScrollbarAxis,
        input::{DisplayMap, EditorScrollbarContext, EditorScrollbarRenderer, EditorState},
    },
    div, fill, point, px, relative, size,
};

use super::smooth_scroll::SmoothEditorScroll;

/// Returns an editor scrollbar renderer that suppresses the built-in vertical
/// scrollbar (replaced by a [`Minimap`]) while retaining the horizontal
/// scrollbar when horizontal overflow exists.
pub(crate) fn horizontal_only_scrollbar_renderer() -> EditorScrollbarRenderer {
    Rc::new(
        |context: EditorScrollbarContext, _: &mut Window, _: &mut App| {
            if context.axis() == ScrollbarAxis::Both {
                Scrollbar::new(&context)
                    .axis(ScrollbarAxis::Horizontal)
                    .into_any_element()
            } else {
                div().into_any_element()
            }
        },
    )
}

pub(crate) const MINIMAP_SCALE: f64 = 0.08;
const MINIMAP_INK_TOP: f64 = 0.2;
const MINIMAP_INK_BOTTOM: f64 = 0.8;
const MINIMAP_INK_DENSITY: f64 = 0.55;
const TILE_DEVICE_HEIGHT: i64 = 256;
const TILE_CACHE_CAPACITY: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MinimapLineRun {
    pub(crate) start: f64,
    pub(crate) end: f64,
    pub(crate) color: Hsla,
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MinimapModel {
    pub(crate) rows: Vec<Vec<MinimapLineRun>>,
    line_rows: Vec<usize>,
}

#[cfg(test)]
impl MinimapModel {
    pub(crate) fn row_for_line(&self, line: usize) -> usize {
        self.line_rows
            .get(line)
            .copied()
            .unwrap_or_else(|| self.rows.len().saturating_sub(1))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct MinimapSource {
    revision: u64,
    text: String,
    spans: Vec<(Range<usize>, Hsla)>,
    line_ranges: Vec<Range<usize>>,
    foreground: Hsla,
}

impl MinimapSource {
    fn new(
        revision: u64,
        text: String,
        spans: Vec<(Range<usize>, Hsla)>,
        foreground: Hsla,
    ) -> Self {
        let line_ranges = compute_line_ranges(&text);
        Self {
            revision,
            text,
            spans,
            line_ranges,
            foreground,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MinimapRowsKey {
    revision: u64,
    foreground: [u32; 4],
    use_display_map: bool,
    display_map_version: usize,
    display_row_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MinimapTileCacheKey {
    rows_key: MinimapRowsKey,
    pixel_width: u32,
    scale_factor_bits: u64,
    line_px_bits: u64,
    char_advance_bits: u64,
    scroll_x_bits: u64,
}

#[derive(Clone)]
struct CachedTile {
    dev_top: i64,
    dev_height: u32,
    image: Option<Arc<RenderImage>>,
}

fn hsla_bits(color: Hsla) -> [u32; 4] {
    [
        color.h.to_bits(),
        color.s.to_bits(),
        color.l.to_bits(),
        color.a.to_bits(),
    ]
}

#[derive(Default)]
pub(crate) struct MinimapState {
    cached_revision: Option<u64>,
    cached_foreground: Option<Hsla>,
    source: Option<Rc<MinimapSource>>,
    cached_rows_key: Option<MinimapRowsKey>,
    cached_rows_start: usize,
    cached_rows: VecDeque<Vec<MinimapLineRun>>,
    cached_tile_key: Option<MinimapTileCacheKey>,
    tiles: HashMap<i64, CachedTile>,
    tile_lru: VecDeque<i64>,
    dragging: Rc<Cell<bool>>,
    drag_offset: Rc<Cell<f64>>,
    hovered: Rc<Cell<bool>>,
}

impl MinimapState {
    pub(crate) fn ensure_source(
        &mut self,
        revision: u64,
        foreground: Hsla,
        build: impl FnOnce() -> (String, Vec<(Range<usize>, Hsla)>),
    ) -> Rc<MinimapSource> {
        if self.cached_revision != Some(revision)
            || self.cached_foreground != Some(foreground)
            || self.source.is_none()
        {
            let (text, spans) = build();
            self.source = Some(Rc::new(MinimapSource::new(
                revision, text, spans, foreground,
            )));
            self.cached_revision = Some(revision);
            self.cached_foreground = Some(foreground);
            self.cached_rows_key = None;
            self.cached_rows_start = 0;
            self.cached_rows.clear();
        }
        self.source
            .as_ref()
            .cloned()
            .expect("minimap source built before use")
    }

    fn clear_tiles(&mut self, evicted: &mut Vec<Arc<RenderImage>>) {
        for (_, tile) in self.tiles.drain() {
            if let Some(image) = tile.image {
                evicted.push(image);
            }
        }
        self.tile_lru.clear();
        self.cached_tile_key = None;
    }

    fn touch_tile(&mut self, tile_index: i64) {
        self.tile_lru.retain(|&idx| idx != tile_index);
        self.tile_lru.push_back(tile_index);
    }

    fn insert_tile(
        &mut self,
        tile_index: i64,
        tile: CachedTile,
        evicted: &mut Vec<Arc<RenderImage>>,
    ) {
        if let Some(old) = self.tiles.insert(tile_index, tile)
            && let Some(image) = old.image
        {
            evicted.push(image);
        }
        self.touch_tile(tile_index);
        while self.tiles.len() > TILE_CACHE_CAPACITY {
            let Some(oldest) = self.tile_lru.pop_front() else {
                break;
            };
            if let Some(old) = self.tiles.remove(&oldest)
                && let Some(image) = old.image
            {
                evicted.push(image);
            }
        }
    }

    fn sync_visible_rows(
        &mut self,
        rows_key: MinimapRowsKey,
        visible_rows: Range<usize>,
        source: &MinimapSource,
        display_map: &DisplayMap,
        use_display_map: bool,
    ) {
        let old_start = self.cached_rows_start;
        let old_end = old_start + self.cached_rows.len();
        if self.cached_rows_key != Some(rows_key)
            || visible_rows.is_empty()
            || visible_rows.end <= old_start
            || visible_rows.start >= old_end
        {
            self.cached_rows.clear();
            self.cached_rows_start = visible_rows.start;
            self.cached_rows_key = Some(rows_key);
            self.cached_rows.reserve(visible_rows.len());
            let mut span_index = 0usize;
            let mut last_byte_offset = usize::MAX;
            for row in visible_rows {
                self.cached_rows.push_back(compute_row_runs(
                    row,
                    source,
                    display_map,
                    use_display_map,
                    &mut span_index,
                    &mut last_byte_offset,
                ));
            }
            return;
        }

        while self.cached_rows_start < visible_rows.start {
            self.cached_rows.pop_front();
            self.cached_rows_start += 1;
        }
        while self.cached_rows_start + self.cached_rows.len() > visible_rows.end {
            self.cached_rows.pop_back();
        }

        if visible_rows.start < self.cached_rows_start {
            let missing_start = visible_rows.start;
            let missing_end = self.cached_rows_start;
            let mut prefix = Vec::with_capacity(missing_end - missing_start);
            let mut span_index = 0usize;
            let mut last_byte_offset = usize::MAX;
            for row in missing_start..missing_end {
                prefix.push(compute_row_runs(
                    row,
                    source,
                    display_map,
                    use_display_map,
                    &mut span_index,
                    &mut last_byte_offset,
                ));
            }
            for runs in prefix.into_iter().rev() {
                self.cached_rows.push_front(runs);
            }
            self.cached_rows_start = missing_start;
        }

        let current_end = self.cached_rows_start + self.cached_rows.len();
        if current_end < visible_rows.end {
            let mut span_index = 0usize;
            let mut last_byte_offset = usize::MAX;
            for row in current_end..visible_rows.end {
                self.cached_rows.push_back(compute_row_runs(
                    row,
                    source,
                    display_map,
                    use_display_map,
                    &mut span_index,
                    &mut last_byte_offset,
                ));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_visible_tiles(
        &mut self,
        source: &MinimapSource,
        display_map: &DisplayMap,
        use_display_map: bool,
        display_map_version: usize,
        row_count: usize,
        geometry: MinimapGeometry,
        char_advance: f64,
        scroll_x: f64,
        width: f64,
        area_height: f64,
        scale_factor: f64,
        evicted: &mut Vec<Arc<RenderImage>>,
    ) -> (u32, Vec<CachedTile>) {
        if !scale_factor.is_finite()
            || scale_factor <= 0.0
            || !width.is_finite()
            || width <= 0.0
            || !area_height.is_finite()
            || area_height <= 0.0
            || geometry.line_px <= 0.0
            || row_count == 0
        {
            return (0, Vec::new());
        }

        let pixel_width = (width * scale_factor).round().max(1.0) as u32;
        let rows_key = MinimapRowsKey {
            revision: source.revision,
            foreground: hsla_bits(source.foreground),
            use_display_map,
            display_map_version,
            display_row_count: row_count,
        };
        let tile_key = MinimapTileCacheKey {
            rows_key,
            pixel_width,
            scale_factor_bits: scale_factor.to_bits(),
            line_px_bits: geometry.line_px.to_bits(),
            char_advance_bits: char_advance.to_bits(),
            scroll_x_bits: scroll_x.to_bits(),
        };
        if self.cached_tile_key != Some(tile_key) {
            self.clear_tiles(evicted);
            self.cached_tile_key = Some(tile_key);
        }

        let total_doc_height_px =
            ((row_count as f64 * geometry.line_px) * scale_factor).ceil().max(0.0) as i64;
        let visible_min_y = (geometry.minimap_scroll * scale_factor).floor().max(0.0) as i64;
        let visible_max_y = ((geometry.minimap_scroll + area_height) * scale_factor)
            .ceil()
            .max(0.0)
            .min(total_doc_height_px as f64) as i64;
        if visible_max_y <= visible_min_y {
            return (pixel_width, Vec::new());
        }

        let first_tile = visible_min_y.div_euclid(TILE_DEVICE_HEIGHT);
        let last_tile = (visible_max_y - 1).div_euclid(TILE_DEVICE_HEIGHT);
        let logical_width = f64::from(pixel_width) / scale_factor;
        let inset = 3.0;
        let content_left = inset;
        let content_right = (logical_width - inset).max(content_left);

        let mut missing_tiles = Vec::new();
        for tile_index in first_tile..=last_tile {
            if !self.tiles.contains_key(&tile_index) {
                missing_tiles.push(tile_index);
            }
        }

        if !missing_tiles.is_empty() {
            let min_tile_y = (missing_tiles[0] * TILE_DEVICE_HEIGHT) as f64 / scale_factor;
            let max_tile_y = (((*missing_tiles.last().unwrap() + 1) * TILE_DEVICE_HEIGHT)
                .min(total_doc_height_px)) as f64
                / scale_factor;
            let start_row = (min_tile_y / geometry.line_px).floor().max(0.0) as usize;
            let end_row = (max_tile_y / geometry.line_px)
                .ceil()
                .min(row_count as f64) as usize;
            let row_range = start_row.min(row_count)..end_row.max(start_row.min(row_count));
            self.sync_visible_rows(rows_key, row_range, source, display_map, use_display_map);

            let row_height = geometry.line_px;
            let mut ink_rects = Vec::new();
            for tile_index in missing_tiles {
                let dev_top = tile_index * TILE_DEVICE_HEIGHT;
                let dev_bottom = (dev_top + TILE_DEVICE_HEIGHT).min(total_doc_height_px);
                let dev_height = (dev_bottom - dev_top).max(0) as u32;
                if dev_height == 0 {
                    continue;
                }
                let doc_top = dev_top as f64 / scale_factor;
                let doc_bottom = dev_bottom as f64 / scale_factor;
                let tile_start_row = (doc_top / row_height).floor().max(0.0) as usize;
                let tile_end_row = (doc_bottom / row_height)
                    .ceil()
                    .min(row_count as f64) as usize;

                ink_rects.clear();
                let cached_end = self.cached_rows_start + self.cached_rows.len();
                let clamped_start = tile_start_row.max(self.cached_rows_start);
                let clamped_end = tile_end_row.min(cached_end);
                for row in clamped_start..clamped_end {
                    let y = row as f64 * row_height;
                    let runs = &self.cached_rows[row - self.cached_rows_start];
                    for run in runs {
                        if let Some((x, end)) = minimap_run_span(
                            run.start,
                            run.end,
                            char_advance,
                            geometry.scale,
                            scroll_x,
                            content_left,
                            content_right,
                        ) {
                            ink_rects.push(MinimapInkRect {
                                rect: MinimapRect {
                                    left: x,
                                    top: y + row_height * MINIMAP_INK_TOP,
                                    right: end,
                                    bottom: y + row_height * MINIMAP_INK_BOTTOM,
                                },
                                color: run.color,
                            });
                        }
                    }
                }

                let image = rasterize_minimap_tile(
                    &ink_rects,
                    scale_factor,
                    pixel_width,
                    dev_top,
                    dev_height,
                );
                self.insert_tile(
                    tile_index,
                    CachedTile {
                        dev_top,
                        dev_height,
                        image,
                    },
                    evicted,
                );
            }
        }

        let mut visible = Vec::with_capacity((last_tile - first_tile + 1) as usize);
        for tile_index in first_tile..=last_tile {
            if let Some(tile) = self.tiles.get(&tile_index).cloned() {
                self.touch_tile(tile_index);
                visible.push(tile);
            }
        }
        (pixel_width, visible)
    }
}

fn compute_row_runs(
    row: usize,
    source: &MinimapSource,
    display_map: &DisplayMap,
    use_display_map: bool,
    span_index: &mut usize,
    last_byte_offset: &mut usize,
) -> Vec<MinimapLineRun> {
    let range = if use_display_map {
        display_row_range(row, source, display_map)
            .unwrap_or_else(|| source.line_ranges.get(row).cloned())
    } else {
        source.line_ranges.get(row).cloned()
    };
    let Some(range) = range.filter(|range| !range.is_empty()) else {
        return Vec::new();
    };
    let Some(row_text) = source.text.get(range.clone()) else {
        return Vec::new();
    };
    if range.start < *last_byte_offset {
        *span_index = source
            .spans
            .partition_point(|(span, _)| span.end <= range.start);
    }
    *last_byte_offset = range.start;
    build_row_runs(
        row_text,
        range.start,
        &source.spans,
        span_index,
        source.foreground,
    )
}

fn compute_line_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            ranges.push(start..index);
            start = index + 1;
        }
    }
    ranges.push(start..text.len());
    ranges
}

fn build_row_runs(
    row_text: &str,
    row_start: usize,
    spans: &[(Range<usize>, Hsla)],
    span_index: &mut usize,
    foreground: Hsla,
) -> Vec<MinimapLineRun> {
    let mut runs = Vec::new();
    let mut column = 0usize;
    let mut previous: Option<(usize, usize, Hsla)> = None;
    for (row_byte_offset, character) in row_text.char_indices() {
        let byte_offset = row_start + row_byte_offset;
        if character == '\t' {
            column = ((column / 4) + 1) * 4;
            continue;
        }
        if character.is_whitespace() {
            column += 1;
            continue;
        }
        while *span_index < spans.len() && spans[*span_index].0.end <= byte_offset {
            *span_index += 1;
        }
        let color = spans
            .get(*span_index)
            .filter(|(range, _)| range.start <= byte_offset && byte_offset < range.end)
            .map_or(foreground, |(_, color)| *color);
        match previous.take() {
            Some((start, end, previous_color)) if previous_color == color && end == column => {
                previous = Some((start, column + 1, previous_color));
            }
            Some((start, end, previous_color)) => {
                runs.push(MinimapLineRun {
                    start: start as f64,
                    end: end as f64,
                    color: previous_color,
                });
                previous = Some((column, column + 1, color));
            }
            None => previous = Some((column, column + 1, color)),
        }
        column += 1;
    }
    if let Some((start, end, color)) = previous {
        runs.push(MinimapLineRun {
            start: start as f64,
            end: end as f64,
            color,
        });
    }
    runs
}

#[cfg(test)]
fn build_minimap_model(
    text: &str,
    spans: &[(Range<usize>, Hsla)],
    foreground: Hsla,
    row_ranges: &[Option<Range<usize>>],
    line_rows: Vec<usize>,
) -> MinimapModel {
    let mut rows = vec![Vec::new(); row_ranges.len()];
    let mut span_index = 0;

    for (row_index, range) in row_ranges.iter().enumerate() {
        let Some(range) = range else {
            continue;
        };
        let Some(row_text) = text.get(range.clone()) else {
            continue;
        };
        rows[row_index] = build_row_runs(row_text, range.start, spans, &mut span_index, foreground);
    }

    MinimapModel { rows, line_rows }
}

fn display_row_range(
    row: usize,
    source: &MinimapSource,
    display_map: &DisplayMap,
) -> Option<Option<Range<usize>>> {
    let display_row_count = display_map.display_row_count();
    if display_row_count == 0 || row >= display_row_count {
        return None;
    }
    if display_map.is_spacer_row(row) {
        return Some(None);
    }

    let line = display_map.display_row_to_buffer_line(row);
    let line_range = source.line_ranges.get(line)?;
    let start = display_map.display_row_column_to_offset(row, 0);
    if start < line_range.start || start > line_range.end || start > source.text.len() {
        return None;
    }
    let end = display_map.display_row_column_to_offset(row, line_range.end - start);
    if end < start || end > line_range.end || end > source.text.len() {
        return None;
    }
    Some(Some(start..end))
}

fn minimap_run_span(
    start_col: f64,
    end_col: f64,
    char_advance: f64,
    scale: f64,
    scroll_x: f64,
    content_left: f64,
    content_right: f64,
) -> Option<(f64, f64)> {
    let start = content_left + (start_col * char_advance + scroll_x) * scale;
    let end = content_left + (end_col * char_advance + scroll_x) * scale;
    let clipped_start = start.max(content_left);
    let clipped_end = end.min(content_right);
    (clipped_end > clipped_start).then_some((clipped_start, clipped_end))
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct MinimapRect {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

#[derive(Clone, Copy, Debug)]
struct MinimapInkRect {
    rect: MinimapRect,
    color: Hsla,
}

#[derive(Clone, Copy, Default)]
struct MinimapPixelAccumulation {
    red: f64,
    green: f64,
    blue: f64,
    coverage: f64,
    alpha: f64,
}

struct ClippedInkRect {
    rect: MinimapRect,
    color: Rgba,
    first_y: i64,
    end_y: i64,
    first_x: i64,
    end_x: i64,
}

fn rasterize_minimap_bgra(
    rects: &[MinimapInkRect],
    scale_factor: f64,
    pixel_width: u32,
    dev_top: i64,
    dev_height: u32,
) -> Option<Vec<u8>> {
    if !scale_factor.is_finite() || scale_factor <= 0.0 || pixel_width == 0 || dev_height == 0 {
        return None;
    }

    let min_x = 0i64;
    let max_x = i64::from(pixel_width);
    let min_y = dev_top;
    let max_y = dev_top + i64::from(dev_height);
    let clip = MinimapRect {
        left: 0.0,
        top: min_y as f64 / scale_factor,
        right: max_x as f64 / scale_factor,
        bottom: max_y as f64 / scale_factor,
    };

    let mut clipped_rects = Vec::with_capacity(rects.len());
    let mut sorted = true;
    let mut prev_first_y = i64::MIN;
    for ink in rects {
        let rect = ink.rect;
        if ![rect.left, rect.top, rect.right, rect.bottom]
            .into_iter()
            .all(f64::is_finite)
        {
            continue;
        }
        let clipped = MinimapRect {
            left: rect.left.max(clip.left),
            top: rect.top.max(clip.top),
            right: rect.right.min(clip.right),
            bottom: rect.bottom.min(clip.bottom),
        };
        if clipped.right <= clipped.left || clipped.bottom <= clipped.top {
            continue;
        }
        let first_y = ((clipped.top * scale_factor).floor() as i64).max(min_y);
        let end_y = ((clipped.bottom * scale_factor).ceil() as i64).min(max_y);
        let first_x = ((clipped.left * scale_factor).floor() as i64).max(min_x);
        let end_x = ((clipped.right * scale_factor).ceil() as i64).min(max_x);
        if first_y >= end_y || first_x >= end_x {
            continue;
        }
        if first_y < prev_first_y {
            sorted = false;
        }
        prev_first_y = first_y;
        clipped_rects.push(ClippedInkRect {
            rect: clipped,
            color: ink.color.to_rgb(),
            first_y,
            end_y,
            first_x,
            end_x,
        });
    }

    if clipped_rects.is_empty() {
        return None;
    }
    if !sorted {
        clipped_rects.sort_by_key(|item| item.first_y);
    }

    let width = pixel_width as usize;
    let height = dev_height as usize;
    let mut bgra = vec![0u8; width * height * 4];
    let mut pixels = vec![MinimapPixelAccumulation::default(); width];
    let mut active: Vec<usize> = Vec::new();
    let mut next_rect = 0usize;
    let mut pixel_y = min_y;
    let mut any_ink = false;

    while pixel_y < max_y {
        if active.is_empty() {
            if next_rect >= clipped_rects.len() {
                break;
            }
            pixel_y = pixel_y.max(clipped_rects[next_rect].first_y);
            if pixel_y >= max_y {
                break;
            }
        }
        while next_rect < clipped_rects.len() && clipped_rects[next_rect].first_y <= pixel_y {
            if clipped_rects[next_rect].end_y > pixel_y {
                active.push(next_rect);
            }
            next_rect += 1;
        }
        if active.is_empty() {
            pixel_y += 1;
            continue;
        }

        let pixel_top = pixel_y as f64 / scale_factor;
        let pixel_bottom = (pixel_y + 1) as f64 / scale_factor;
        let mut min_touched = width;
        let mut max_touched = 0usize;

        for &rect_idx in &active {
            let item = &clipped_rects[rect_idx];
            let rect = item.rect;
            let overlap_top = rect.top.max(pixel_top);
            let overlap_bottom = rect.bottom.min(pixel_bottom);
            if overlap_bottom <= overlap_top {
                continue;
            }
            let color = item.color;
            let y_coverage = (overlap_bottom - overlap_top) * scale_factor;
            let alpha_clamped = f64::from(color.a.clamp(0.0, 1.0));
            let r = f64::from(color.r);
            let g = f64::from(color.g);
            let b = f64::from(color.b);
            let start_col = item.first_x as usize;
            let end_col = item.end_x as usize;
            min_touched = min_touched.min(start_col);
            max_touched = max_touched.max(end_col);

            for pixel_x in item.first_x..item.end_x {
                let pixel_left = pixel_x as f64 / scale_factor;
                let pixel_right = (pixel_x + 1) as f64 / scale_factor;
                let overlap_left = rect.left.max(pixel_left);
                let overlap_right = rect.right.min(pixel_right);
                if overlap_right <= overlap_left {
                    continue;
                }

                let coverage =
                    ((overlap_right - overlap_left) * scale_factor * y_coverage).clamp(0.0, 1.0);
                let weight = coverage * alpha_clamped;
                let pixel = &mut pixels[pixel_x as usize];
                pixel.red += r * weight;
                pixel.green += g * weight;
                pixel.blue += b * weight;
                pixel.coverage += coverage;
                pixel.alpha += weight;
            }
        }

        if min_touched < max_touched {
            let row_offset = ((pixel_y - min_y) as usize) * width * 4;
            for (offset, slot) in pixels[min_touched..max_touched].iter_mut().enumerate() {
                let pixel = std::mem::take(slot);
                if pixel.alpha <= 0.0 {
                    continue;
                }
                let alpha = (pixel.coverage.min(1.0)
                    * (pixel.alpha / pixel.coverage)
                    * MINIMAP_INK_DENSITY)
                    .clamp(0.0, 1.0);
                let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                let a = channel(alpha);
                if a == 0 {
                    continue;
                }
                any_ink = true;
                let dst = row_offset + (min_touched + offset) * 4;
                // RenderImage stores straight (un-premultiplied) BGRA8 pixels.
                bgra[dst] = channel(pixel.blue / pixel.alpha);
                bgra[dst + 1] = channel(pixel.green / pixel.alpha);
                bgra[dst + 2] = channel(pixel.red / pixel.alpha);
                bgra[dst + 3] = a;
            }
        }

        let next_y = pixel_y + 1;
        active.retain(|&idx| clipped_rects[idx].end_y > next_y);
        pixel_y = next_y;
    }

    any_ink.then_some(bgra)
}

fn rasterize_minimap_tile(
    rects: &[MinimapInkRect],
    scale_factor: f64,
    pixel_width: u32,
    dev_top: i64,
    dev_height: u32,
) -> Option<Arc<RenderImage>> {
    let bgra = rasterize_minimap_bgra(rects, scale_factor, pixel_width, dev_top, dev_height)?;
    let buffer = image::RgbaImage::from_raw(pixel_width, dev_height, bgra)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MinimapGeometry {
    pub(crate) area_height: f64,
    pub(crate) line_px: f64,
    pub(crate) scale: f64,
    pub(crate) content_height: f64,
    pub(crate) viewport_height: f64,
    pub(crate) max_editor_scroll: f64,
    pub(crate) minimap_scroll: f64,
    pub(crate) slider: Option<(f64, f64)>,
}

impl MinimapGeometry {
    pub(crate) fn new(
        area_height: f64,
        scale: f64,
        line_height: f64,
        content_height: f64,
        viewport_height: f64,
        scroll_y: f64,
    ) -> Self {
        let area_height = area_height.max(0.0);
        let scale = scale.max(0.0);
        let line_px = line_height.max(0.0) * scale;
        let content_height = content_height.max(0.0);
        let viewport_height = viewport_height.max(0.0);
        let max_editor_scroll = (content_height - viewport_height).max(0.0);
        let scroll_fraction = if max_editor_scroll > 0.0 {
            (-scroll_y / max_editor_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let minimap_content_height = content_height * scale;
        let max_minimap_scroll = (minimap_content_height - area_height).max(0.0);
        let minimap_scroll = scroll_fraction * max_minimap_scroll;
        let slider = (max_editor_scroll > 0.0 && area_height > 0.0).then(|| {
            let height = (viewport_height * scale).min(area_height);
            let top =
                (-scroll_y * scale - minimap_scroll).clamp(0.0, (area_height - height).max(0.0));
            (top, height)
        });

        Self {
            area_height,
            line_px,
            scale,
            content_height,
            viewport_height,
            max_editor_scroll,
            minimap_scroll,
            slider,
        }
    }

    pub(crate) fn scroll_for_y(self, y: f64, grab_offset: f64) -> f64 {
        let Some(_) = self.slider else {
            return 0.0;
        };
        let max_minimap_scroll = (self.content_height * self.scale - self.area_height).max(0.0);
        let travel = (self.max_editor_scroll * self.scale - max_minimap_scroll).max(0.0);
        let top = (y - grab_offset).clamp(0.0, travel);
        let scroll = if travel > 0.0 {
            top / travel * self.max_editor_scroll
        } else {
            0.0
        };
        -scroll
    }

    fn visible_rows(self, row_count: usize) -> Range<usize> {
        if self.line_px <= 0.0 || self.area_height <= 0.0 {
            return 0..0;
        }
        let start = (self.minimap_scroll / self.line_px).floor().max(0.0) as usize;
        let end = ((self.minimap_scroll + self.area_height) / self.line_px)
            .ceil()
            .min(row_count as f64) as usize;
        start.min(row_count)..end.max(start.min(row_count))
    }
}

pub(crate) struct Minimap {
    id: ElementId,
    editor: Entity<EditorState>,
    smooth: SmoothEditorScroll,
    source: Rc<MinimapSource>,
    char_advance: f64,
    markers: Rc<Vec<(usize, Hsla)>>,
    background: Hsla,
    track: Hsla,
    thumb: Hsla,
    active_thumb: Hsla,
    state: Rc<RefCell<MinimapState>>,
    on_hover_change: Rc<dyn Fn(&mut App)>,
    child: AnyElement,
}

impl Minimap {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: impl Into<ElementId>,
        smooth: &SmoothEditorScroll,
        source: Rc<MinimapSource>,
        char_advance: f64,
        markers: Rc<Vec<(usize, Hsla)>>,
        background: Hsla,
        track: Hsla,
        thumb: Hsla,
        active_thumb: Hsla,
        state: &Rc<RefCell<MinimapState>>,
        on_hover_change: Rc<dyn Fn(&mut App)>,
    ) -> Self {
        Self {
            id: id.into(),
            editor: smooth.editor().clone(),
            smooth: smooth.clone(),
            source,
            char_advance,
            markers,
            background,
            track,
            thumb,
            active_thumb,
            state: state.clone(),
            on_hover_change,
            child: div().size_full().into_any_element(),
        }
    }

    pub(crate) fn element_width() -> gpui_kit::DefiniteLength {
        relative(MINIMAP_SCALE as f32)
    }
}

impl Element for Minimap {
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
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<gpui_kit::Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.child.prepaint(window, cx);
        hitbox
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<gpui_kit::Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        let area_height = f64::from(f32::from(bounds.size.height));
        let left = f64::from(f32::from(bounds.left()));
        let top = f64::from(f32::from(bounds.top()));
        let width = f64::from(f32::from(bounds.size.width));
        let scale_factor = f64::from(window.scale_factor());

        let mut evicted_images = Vec::new();
        let (geometry, pixel_width, visible_tiles, marker_rows) = {
            let editor_state = self.editor.read(cx);
            let line_height = f64::from(f32::from(
                editor_state
                    .line_height()
                    .unwrap_or_else(|| window.line_height()),
            ));
            let content_height = editor_state.content_height_f64();
            let viewport_height = f64::from(f32::from(editor_state.input_bounds().size.height));
            let scroll_y = editor_state.scroll_y_f64();
            let scroll_x = f64::from(f32::from(editor_state.scroll_offset().x));
            let geometry = MinimapGeometry::new(
                area_height,
                MINIMAP_SCALE,
                line_height,
                content_height,
                viewport_height,
                scroll_y,
            );
            let display_map = editor_state.display_map();
            let display_row_count = display_map.display_row_count();
            let use_display_map =
                display_row_count > 0 && display_map.text().len() == self.source.text.len();
            let row_count = if use_display_map {
                display_row_count
            } else {
                self.source.line_ranges.len()
            };
            let (pixel_width, visible_tiles) = self.state.borrow_mut().ensure_visible_tiles(
                &self.source,
                display_map,
                use_display_map,
                display_map.version(),
                row_count,
                geometry,
                self.char_advance,
                scroll_x,
                width,
                area_height,
                scale_factor,
                &mut evicted_images,
            );
            let marker_rows = if self.markers.is_empty() {
                Vec::new()
            } else {
                let visible_rows = geometry.visible_rows(row_count);
                let buffer_line_count = display_map.buffer_line_count();
                self.markers
                    .iter()
                    .filter_map(|&(line, color)| {
                        let row = if use_display_map {
                            if line < buffer_line_count {
                                display_map.buffer_line_to_display_row(line)
                            } else {
                                row_count.saturating_sub(1)
                            }
                        } else {
                            line.min(row_count.saturating_sub(1))
                        };
                        visible_rows.contains(&row).then_some((row, color))
                    })
                    .collect::<Vec<_>>()
            };
            (geometry, pixel_width, visible_tiles, marker_rows)
        };

        for evicted in evicted_images {
            let _ = window.drop_image(evicted);
        }

        window.paint_quad(fill(bounds, self.background));
        if geometry.slider.is_some() {
            window.paint_quad(fill(
                Bounds::new(
                    point(px(f32::from(bounds.right()) - 4.0), bounds.top()),
                    size(px(3.0), bounds.size.height),
                ),
                self.track,
            ));
        }

        let row_height = geometry.line_px;
        if pixel_width > 0 && scale_factor > 0.0 {
            let tile_logical_width = f64::from(pixel_width) / scale_factor;
            for tile in visible_tiles {
                let Some(image) = tile.image else {
                    continue;
                };
                let tile_doc_top = tile.dev_top as f64 / scale_factor;
                let tile_logical_height = f64::from(tile.dev_height) / scale_factor;
                let tile_bounds = Bounds::new(
                    point(
                        bounds.left(),
                        px((top + tile_doc_top - geometry.minimap_scroll) as f32),
                    ),
                    size(px(tile_logical_width as f32), px(tile_logical_height as f32)),
                );
                let _ = window.paint_image(
                    bounds,
                    tile_bounds,
                    Corners::default(),
                    image,
                    0,
                    false,
                );
            }
        }
        for (row, color) in marker_rows {
            let y = top + row as f64 * geometry.line_px - geometry.minimap_scroll;
            window.paint_quad(fill(
                Bounds::new(
                    point(px((left + width - 6.0) as f32), px(y as f32)),
                    size(px(4.0), px(row_height as f32)),
                ),
                color,
            ));
        }
        if let Some((slider_top, slider_height)) = geometry.slider {
            let is_active = self.state.borrow().dragging.get() || self.state.borrow().hovered.get();
            let color = if is_active {
                self.active_thumb
            } else {
                self.thumb
            };
            window.paint_quad(fill(
                Bounds::new(
                    point(px((left + 1.0) as f32), px((top + slider_top) as f32)),
                    size(px((width - 2.0).max(1.0) as f32), px(slider_height as f32)),
                ),
                color,
            ));
        }

        let smooth = self.smooth.clone();
        let bounds_for_scroll = bounds;
        let hitbox_id = hitbox.id;
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !hitbox_id.should_handle_scroll(window) {
                return;
            }
            smooth.handle_wheel(event, false, window, cx);
        });

        let editor = self.editor.clone();
        let smooth = self.smooth.clone();
        let state = self.state.clone();
        let notify = self.on_hover_change.clone();
        let bounds_for_click = bounds_for_scroll;
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !bounds_for_click.contains(&event.position) {
                return;
            }
            let geometry = geometry_for_editor(&editor, geometry, window, cx);
            let local_y = f64::from(f32::from(event.position.y - bounds_for_click.top()));
            let grab_offset = geometry.slider.map_or(0.0, |(slider_top, slider_height)| {
                if (slider_top..=slider_top + slider_height).contains(&local_y) {
                    local_y - slider_top
                } else {
                    slider_height / 2.0
                }
            });
            state.borrow().drag_offset.set(grab_offset);
            state.borrow().dragging.set(true);
            smooth.scroll_to_y(geometry.scroll_for_y(local_y, grab_offset), window, cx);
            notify(cx);
            cx.stop_propagation();
        });

        let editor = self.editor.clone();
        let smooth = self.smooth.clone();
        let state = self.state.clone();
        let notify = self.on_hover_change.clone();
        let bounds_for_move = bounds;
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let hovering = bounds_for_move.contains(&event.position);
            let changed = state.borrow().hovered.replace(hovering) != hovering;
            if state.borrow().dragging.get() {
                let geometry = geometry_for_editor(&editor, geometry, window, cx);
                let local_y = f64::from(f32::from(event.position.y - bounds_for_move.top()));
                let target_y = geometry.scroll_for_y(local_y, state.borrow().drag_offset.get());
                smooth.scroll_to_y(target_y, window, cx);
                cx.stop_propagation();
            }
            if changed {
                notify(cx);
            }
        });

        let state = self.state.clone();
        let notify = self.on_hover_change.clone();
        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture && state.borrow().dragging.replace(false) {
                notify(cx);
            }
        });
    }
}

fn geometry_for_editor(
    editor: &Entity<EditorState>,
    geometry: MinimapGeometry,
    window: &Window,
    cx: &App,
) -> MinimapGeometry {
    let state = editor.read(cx);
    MinimapGeometry::new(
        geometry.area_height,
        geometry.scale,
        f64::from(f32::from(
            state.line_height().unwrap_or_else(|| window.line_height()),
        )),
        state.content_height_f64(),
        f64::from(f32::from(state.input_bounds().size.height)),
        state.scroll_y_f64(),
    )
}

#[cfg(test)]
mod tests {
    use gpui_kit::hsla;

    use super::{
        MINIMAP_INK_DENSITY, MINIMAP_SCALE, MinimapGeometry, MinimapInkRect, MinimapRect,
        build_minimap_model, minimap_run_span, rasterize_minimap_bgra,
    };

    fn ink_rect(
        left: f64,
        top: f64,
        right: f64,
        bottom: f64,
        color: gpui_kit::Hsla,
    ) -> MinimapInkRect {
        MinimapInkRect {
            rect: MinimapRect {
                left,
                top,
                right,
                bottom,
            },
            color,
        }
    }

    fn pixel_at(bgra: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * width + x) * 4) as usize;
        [bgra[idx], bgra[idx + 1], bgra[idx + 2], bgra[idx + 3]]
    }

    #[test]
    fn rasterizer_applies_density_to_a_full_device_pixel() {
        let bgra = rasterize_minimap_bgra(
            &[ink_rect(0.0, 0.0, 1.0, 1.0, hsla(0.0, 1.0, 0.5, 1.0))],
            1.0,
            1,
            0,
            1,
        )
        .unwrap();

        let [b, g, r, a] = pixel_at(&bgra, 1, 0, 0);
        assert_eq!((r, g, b), (255, 0, 0));
        assert!((f64::from(a) / 255.0 - MINIMAP_INK_DENSITY).abs() < 0.005);
    }

    #[test]
    fn rasterizer_fills_adjacent_columns_with_identical_color() {
        let bgra = rasterize_minimap_bgra(
            &[ink_rect(0.0, 0.0, 2.0, 1.0, hsla(0.0, 1.0, 0.5, 1.0))],
            1.0,
            2,
            0,
            1,
        )
        .unwrap();

        assert_eq!(pixel_at(&bgra, 2, 0, 0), pixel_at(&bgra, 2, 1, 0));
        assert!(pixel_at(&bgra, 2, 0, 0)[3] > 0);
    }

    #[test]
    fn rasterizer_softens_a_half_pixel_wide_run() {
        let bgra = rasterize_minimap_bgra(
            &[ink_rect(0.0, 0.0, 0.5, 1.0, hsla(0.0, 1.0, 0.5, 1.0))],
            1.0,
            1,
            0,
            1,
        )
        .unwrap();

        let [_, _, _, a] = pixel_at(&bgra, 1, 0, 0);
        assert!((f64::from(a) / 255.0 - MINIMAP_INK_DENSITY / 2.0).abs() < 0.005);
    }

    #[test]
    fn rasterizer_aligns_pixels_at_high_dpi() {
        let bgra = rasterize_minimap_bgra(
            &[ink_rect(0.5, 1.0, 1.0, 1.5, hsla(0.0, 1.0, 0.5, 1.0))],
            2.0,
            4,
            0,
            4,
        )
        .unwrap();

        assert_eq!(pixel_at(&bgra, 4, 0, 2)[3], 0);
        assert!(pixel_at(&bgra, 4, 1, 2)[3] > 0);
        assert_eq!(pixel_at(&bgra, 4, 2, 2)[3], 0);
        assert_eq!(pixel_at(&bgra, 4, 1, 1)[3], 0);
        assert_eq!(pixel_at(&bgra, 4, 1, 3)[3], 0);
    }

    #[test]
    fn rasterizer_mixes_overlapping_colors_and_caps_coverage() {
        let bgra = rasterize_minimap_bgra(
            &[
                ink_rect(0.0, 0.0, 1.0, 1.0, hsla(0.0, 1.0, 0.5, 1.0)),
                ink_rect(0.0, 0.0, 1.0, 1.0, hsla(2.0 / 3.0, 1.0, 0.5, 1.0)),
            ],
            1.0,
            1,
            0,
            1,
        )
        .unwrap();

        let [b, _, r, a] = pixel_at(&bgra, 1, 0, 0);
        assert!((f64::from(r) / 255.0 - 0.5).abs() < 0.01);
        assert!((f64::from(b) / 255.0 - 0.5).abs() < 0.01);
        assert!((f64::from(a) / 255.0 - MINIMAP_INK_DENSITY).abs() < 0.005);
    }

    #[test]
    fn rasterizer_returns_none_for_empty_input_or_zero_scale() {
        assert!(rasterize_minimap_bgra(&[], 1.0, 1, 0, 1).is_none());
        assert!(
            rasterize_minimap_bgra(
                &[ink_rect(0.0, 0.0, 1.0, 1.0, hsla(0.0, 1.0, 0.5, 1.0))],
                0.0,
                1,
                0,
                1,
            )
            .is_none()
        );
    }

    #[test]
    fn minimap_runs_follow_horizontal_scroll_and_clip_to_the_content_area() {
        assert_eq!(
            minimap_run_span(2.0, 5.0, 10.0, 0.08, 0.0, 3.0, 20.0),
            Some((4.6, 7.0))
        );
        assert_eq!(
            minimap_run_span(2.0, 5.0, 10.0, 0.08, -10.0, 3.0, 20.0),
            Some((3.8, 6.2))
        );
        assert_eq!(
            minimap_run_span(0.0, 3.0, 10.0, 0.08, -5.0, 3.0, 20.0),
            Some((3.0, 5.0))
        );
        assert_eq!(
            minimap_run_span(2.0, 5.0, 10.0, 0.08, -100.0, 3.0, 20.0),
            None
        );
    }

    #[test]
    fn minimap_scale_is_eight_percent_of_the_text_scale() {
        let geometry = MinimapGeometry::new(100.0, MINIMAP_SCALE, 10.0, 1000.0, 100.0, 0.0);
        assert_eq!(MINIMAP_SCALE, 0.08);
        assert_eq!(geometry.line_px, 10.0 * 0.08);
    }

    #[test]
    fn geometry_scales_and_tracks_the_editor_viewport() {
        let geometry = MinimapGeometry::new(100.0, 0.2, 10.0, 1000.0, 100.0, -450.0);
        assert_eq!(geometry.scale, 0.2);
        assert_eq!(geometry.line_px, 2.0);
        assert_eq!(geometry.slider, Some((40.0, 20.0)));
        assert_eq!(geometry.minimap_scroll, 50.0);
    }

    #[test]
    fn geometry_keeps_scrollable_content_aligned_when_minimap_content_fits() {
        let geometry = MinimapGeometry::new(100.0, 0.2, 10.0, 300.0, 100.0, -100.0);
        assert_eq!(geometry.minimap_scroll, 0.0);
        assert_eq!(geometry.slider, Some((20.0, 20.0)));
    }

    #[test]
    fn geometry_slider_reaches_the_end_of_the_minimap_content() {
        let geometry = MinimapGeometry::new(100.0, 0.2, 10.0, 1000.0, 100.0, -900.0);
        let (top, height) = geometry.slider.unwrap();
        assert_eq!(top + height, 100.0);
    }

    #[test]
    fn geometry_has_no_slider_for_non_scrollable_or_empty_content() {
        assert_eq!(
            MinimapGeometry::new(100.0, 0.2, 10.0, 0.0, 100.0, 0.0).slider,
            None
        );
        assert_eq!(
            MinimapGeometry::new(100.0, 0.2, 10.0, 50.0, 100.0, 0.0).slider,
            None
        );
    }

    #[test]
    fn y_to_scroll_mapping_round_trips_and_clamps_with_a_grab_offset() {
        let geometry = MinimapGeometry::new(100.0, 0.2, 10.0, 1000.0, 100.0, -450.0);
        let (slider_top, _) = geometry.slider.unwrap();
        let grab_offset = 5.0;
        assert_eq!(
            geometry.scroll_for_y(slider_top + grab_offset, grab_offset),
            -450.0
        );
        assert_eq!(geometry.scroll_for_y(-10.0, 10.0), 0.0);
        assert_eq!(geometry.scroll_for_y(110.0, 10.0), -900.0);
    }

    #[test]
    fn minimap_rows_use_display_ranges_for_wrap_spacers_tabs_and_colors() {
        let foreground = hsla(0.0, 0.0, 0.5, 1.0);
        let keyword = hsla(0.1, 0.8, 0.5, 1.0);
        let model = build_minimap_model(
            " a\tb\n xyz",
            &[(1..2, keyword)],
            foreground,
            &[Some(0..3), Some(3..4), None, Some(5..9)],
            vec![0, 3],
        );

        assert_eq!(model.rows.len(), 4);
        assert_eq!(model.rows[0].len(), 1);
        assert_eq!(model.rows[1].len(), 1);
        assert_eq!(model.rows[2].len(), 0);
        assert_eq!(model.rows[3].len(), 1);
        assert_eq!(model.rows[0][0].color, keyword);
        assert_eq!(model.rows[1][0].color, foreground);
        assert_eq!(model.rows[3][0].color, foreground);
        assert_eq!(model.rows[0][0].start, 1.0);
        assert_eq!(model.rows[0][0].end, 2.0);
        assert_eq!(model.row_for_line(1), 3);
    }

    #[test]
    fn ensure_source_caches_by_revision_and_foreground() {
        let mut state = super::MinimapState::default();
        let fg1 = hsla(0.0, 0.0, 0.9, 1.0);
        let fg2 = hsla(0.0, 0.0, 0.1, 1.0);
        let mut calls = 0usize;

        let first = state.ensure_source(1, fg1, || {
            calls += 1;
            ("abc\ndef".to_owned(), Vec::new())
        });
        let second = state.ensure_source(1, fg1, || {
            calls += 1;
            ("should not run".to_owned(), Vec::new())
        });
        assert_eq!(calls, 1);
        assert!(std::rc::Rc::ptr_eq(&first, &second));

        let third = state.ensure_source(2, fg1, || {
            calls += 1;
            ("updated".to_owned(), Vec::new())
        });
        assert_eq!(calls, 2);
        assert!(!std::rc::Rc::ptr_eq(&first, &third));

        let fourth = state.ensure_source(2, fg2, || {
            calls += 1;
            ("updated".to_owned(), Vec::new())
        });
        assert_eq!(calls, 3);
        assert!(!std::rc::Rc::ptr_eq(&third, &fourth));
    }

    #[test]
    fn rasterizer_handles_unsorted_rects_and_stays_fast_for_dense_hidpi_minimap() {
        let unsorted = rasterize_minimap_bgra(
            &[
                ink_rect(0.0, 5.0, 2.0, 6.0, hsla(0.3, 0.8, 0.5, 1.0)),
                ink_rect(0.0, 1.0, 2.0, 2.0, hsla(0.0, 0.8, 0.5, 1.0)),
                ink_rect(1.0, 1.0, 3.0, 2.0, hsla(0.6, 0.8, 0.5, 1.0)),
            ],
            1.0,
            4,
            0,
            8,
        );
        let sorted = rasterize_minimap_bgra(
            &[
                ink_rect(0.0, 1.0, 2.0, 2.0, hsla(0.0, 0.8, 0.5, 1.0)),
                ink_rect(1.0, 1.0, 3.0, 2.0, hsla(0.6, 0.8, 0.5, 1.0)),
                ink_rect(0.0, 5.0, 2.0, 6.0, hsla(0.3, 0.8, 0.5, 1.0)),
            ],
            1.0,
            4,
            0,
            8,
        );
        assert_eq!(unsorted, sorted);

        let color_a = hsla(0.5, 0.8, 0.5, 1.0);
        let color_b = hsla(0.1, 0.8, 0.5, 1.0);
        let mut dense = Vec::with_capacity(500 * 10);
        let line_px = 20.0 * MINIMAP_SCALE;
        for row in 0..500 {
            let y = row as f64 * line_px;
            for token in 0..10 {
                let left = 3.0 + token as f64 * 7.5;
                dense.push(ink_rect(
                    left,
                    y + line_px * 0.2,
                    left + 6.0,
                    y + line_px * 0.8,
                    if token % 2 == 0 { color_a } else { color_b },
                ));
            }
        }
        let start = std::time::Instant::now();
        let tile = rasterize_minimap_bgra(&dense, 2.0, 180, 0, 256);
        let elapsed = start.elapsed();
        assert!(tile.is_some());
        assert!(
            elapsed < std::time::Duration::from_millis(250),
            "rasterizing dense HiDPI minimap tile took too long: {elapsed:?}"
        );
    }

    #[gpui_kit::test]
    fn vertical_scrolling_reuses_cached_minimap_tiles(cx: &mut gpui_kit::TestAppContext) {
        let mut text = String::new();
        for i in 0..1_200 {
            text.push_str(&format!("sig line_{i:04} = 8hAA;\n"));
        }
        let fg = hsla(0.0, 0.0, 1.0, 1.0);
        let source = super::MinimapSource::new(1, text.clone(), Vec::new(), fg);
        cx.update(|cx| {
            let mut map = gpui_kit::base::input::DisplayMap::new(
                gpui_kit::font("Ubuntu Mono"),
                gpui_kit::px(20.0),
                None,
            );
            let rope = gpui_kit::base::input::Rope::from(text.as_str());
            map.set_text(&rope, cx);
            let row_count = map.display_row_count();
            let mut state = super::MinimapState::default();
            let mut evicted = Vec::new();
            let geom0 = MinimapGeometry::new(400.0, MINIMAP_SCALE, 30.0, row_count as f64 * 30.0, 400.0, 0.0);
            let (_, tiles0) = state.ensure_visible_tiles(
                &source,
                &map,
                true,
                map.version(),
                row_count,
                geom0,
                10.0,
                0.0,
                100.0,
                400.0,
                2.0,
                &mut evicted,
            );
            assert!(!tiles0.is_empty());
            let first_id = tiles0[0].image.as_ref().unwrap().id;

            // Scrolling slightly in document space must reuse the exact same RenderImage tile.
            let geom1 = MinimapGeometry::new(400.0, MINIMAP_SCALE, 30.0, row_count as f64 * 30.0, 400.0, -300.0);
            let (_, tiles1) = state.ensure_visible_tiles(
                &source,
                &map,
                true,
                map.version(),
                row_count,
                geom1,
                10.0,
                0.0,
                100.0,
                400.0,
                2.0,
                &mut evicted,
            );
            assert_eq!(tiles1[0].image.as_ref().unwrap().id, first_id);
            assert!(evicted.is_empty());
        });
    }

    #[gpui_kit::test]
    fn display_row_range_partitions_wrapped_lines_accurately(cx: &mut gpui_kit::TestAppContext) {
        let mut text = String::new();
        for i in 0..100 {
            text.push_str(&format!(
                "line {i:03} with enough words to soft-wrap across multiple display rows inside a narrow editor\n"
            ));
        }
        text.push_str("final line");

        let source =
            super::MinimapSource::new(1, text.clone(), Vec::new(), hsla(0.0, 0.0, 1.0, 1.0));
        let (display_row_count, reconstructed) = cx.update(|cx| {
            let mut map = gpui_kit::base::input::DisplayMap::new(
                gpui_kit::font("Ubuntu Mono"),
                gpui_kit::px(14.0),
                Some(gpui_kit::px(180.0)),
            );
            let rope = gpui_kit::base::input::Rope::from(text.as_str());
            map.set_text(&rope, cx);
            let count = map.display_row_count();
            assert!(
                count > source.line_ranges.len(),
                "expected lines to wrap into more display rows than buffer lines"
            );
            let mut by_line: Vec<String> = vec![String::new(); source.line_ranges.len()];
            for row in 0..count {
                let range = super::display_row_range(row, &source, &map)
                    .expect("valid display row range")
                    .expect("no spacer rows");
                let line = map.display_row_to_buffer_line(row);
                by_line[line].push_str(&source.text[range]);
            }
            (count, by_line.join("\n"))
        });
        assert!(display_row_count > 100);
        assert_eq!(reconstructed, text);
    }

    #[gpui_kit::test]
    fn sync_visible_rows_slides_window_and_invalidates_on_rewrap(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let mut text = String::new();
        for i in 0..40 {
            text.push_str(&format!("line_{i:02} alpha beta gamma delta epsilon\n"));
        }
        let fg = hsla(0.0, 0.0, 1.0, 1.0);
        let source = super::MinimapSource::new(1, text.clone(), Vec::new(), fg);
        cx.update(|cx| {
            let mut map = gpui_kit::base::input::DisplayMap::new(
                gpui_kit::font("Ubuntu Mono"),
                gpui_kit::px(14.0),
                Some(gpui_kit::px(160.0)),
            );
            let rope = gpui_kit::base::input::Rope::from(text.as_str());
            map.set_text(&rope, cx);
            let count = map.display_row_count();
            assert!(count >= 40);

            let mut state = super::MinimapState::default();
            let make_key = |m: &gpui_kit::base::input::DisplayMap| super::MinimapRowsKey {
                revision: 1,
                foreground: super::hsla_bits(fg),
                use_display_map: true,
                display_map_version: m.version(),
                display_row_count: m.display_row_count(),
            };

            let key = make_key(&map);
            let expected_row = |row: usize, m: &gpui_kit::base::input::DisplayMap| {
                let mut span_index = 0;
                let mut last_offset = usize::MAX;
                super::compute_row_runs(row, &source, m, true, &mut span_index, &mut last_offset)
            };

            for window in [5..15, 10..20, 7..17, 25..35] {
                state.sync_visible_rows(key, window.clone(), &source, &map, true);
                assert_eq!(state.cached_rows_start, window.start);
                assert_eq!(state.cached_rows.len(), window.len());
                for (offset, row) in window.enumerate() {
                    assert_eq!(state.cached_rows[offset], expected_row(row, &map));
                }
            }

            // Rewrap to a different width and verify cache invalidation updates rows.
            map.on_layout_changed(Some(gpui_kit::px(90.0)), cx);
            let new_key = make_key(&map);
            assert_ne!(new_key, key);
            state.sync_visible_rows(new_key, 0..10, &source, &map, true);
            assert_eq!(state.cached_rows_start, 0);
            assert_eq!(state.cached_rows.len(), 10);
            for (row, actual) in state.cached_rows.iter().enumerate() {
                assert_eq!(actual, &expected_row(row, &map));
            }
        });
    }
}
