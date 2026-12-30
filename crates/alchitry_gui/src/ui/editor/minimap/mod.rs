mod geometry;
mod model;
mod raster;
#[cfg(test)]
mod tests;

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
    MouseMoveEvent, MouseUpEvent, RenderImage, ScrollEvent, Styled, Window,
    base::{
        Scrollbar, ScrollbarAxis,
        input::{DisplayMap, EditorScrollbarContext, EditorScrollbarRenderer, EditorState},
    },
    div, fill, point, px, relative, size,
};

use crate::ui::smooth_scroll::SmoothEditorScroll;

pub(crate) use geometry::MinimapGeometry;
pub(crate) use model::{MinimapLineRun, MinimapSource};
use model::{MinimapRowsKey, compute_row_runs, hsla_bits, minimap_run_span};
use raster::{
    CachedTile, MINIMAP_INK_BOTTOM, MINIMAP_INK_TOP, MinimapInkRect, MinimapRect,
    MinimapTileCacheKey, TILE_CACHE_CAPACITY, TILE_DEVICE_HEIGHT, rasterize_minimap_tile,
};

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
    pub(crate) fn cached_source(&self) -> Option<Rc<MinimapSource>> {
        self.source.as_ref().cloned()
    }

    pub(crate) fn needs_source_refresh(&self, revision: u64, foreground: Hsla) -> bool {
        self.cached_revision != Some(revision)
            || self.cached_foreground != Some(foreground)
            || self.source.is_none()
    }

    pub(crate) fn install_source(
        &mut self,
        revision: u64,
        foreground: Hsla,
        source: MinimapSource,
    ) -> Rc<MinimapSource> {
        let rc = Rc::new(source);
        self.source = Some(rc.clone());
        self.cached_revision = Some(revision);
        self.cached_foreground = Some(foreground);
        self.cached_rows_key = None;
        self.cached_rows_start = 0;
        self.cached_rows.clear();
        rc
    }

    pub(crate) fn ensure_source(
        &mut self,
        revision: u64,
        foreground: Hsla,
        build: impl FnOnce() -> (String, Vec<(Range<usize>, Hsla)>),
    ) -> Rc<MinimapSource> {
        if self.needs_source_refresh(revision, foreground) {
            let (text, spans) = build();
            return self.install_source(
                revision,
                foreground,
                MinimapSource::new(revision, text, spans, foreground),
            );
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
        // When `use_display_map` is false, `MinimapSource` is temporarily behind an in-flight
        // debounced edit refresh; ignore `display_map_version` and reuse existing tiles for the
        // same `source.revision` and viewport geometry until the refreshed source arrives.
        let effective_dm_version = if use_display_map {
            display_map_version
        } else {
            0
        };
        let rows_key = MinimapRowsKey {
            revision: source.revision,
            foreground: hsla_bits(source.foreground),
            use_display_map,
            display_map_version: effective_dm_version,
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
        let reuse_stale_source_tiles = !use_display_map
            && !self.tiles.is_empty()
            && self.cached_tile_key.is_some_and(|prev| {
                prev.rows_key.revision == tile_key.rows_key.revision
                    && prev.rows_key.foreground == tile_key.rows_key.foreground
                    && prev.pixel_width == tile_key.pixel_width
                    && prev.scale_factor_bits == tile_key.scale_factor_bits
                    && prev.line_px_bits == tile_key.line_px_bits
                    && prev.char_advance_bits == tile_key.char_advance_bits
                    && prev.scroll_x_bits == tile_key.scroll_x_bits
            });
        if !reuse_stale_source_tiles && self.cached_tile_key != Some(tile_key) {
            self.clear_tiles(evicted);
            self.cached_tile_key = Some(tile_key);
        }

        let total_doc_height_px = ((row_count as f64 * geometry.line_px) * scale_factor)
            .ceil()
            .max(0.0) as i64;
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
            let end_row = (max_tile_y / geometry.line_px).ceil().min(row_count as f64) as usize;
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
                let tile_end_row = (doc_bottom / row_height).ceil().min(row_count as f64) as usize;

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
                    size(
                        px(tile_logical_width as f32),
                        px(tile_logical_height as f32),
                    ),
                );
                let _ =
                    window.paint_image(bounds, tile_bounds, Corners::default(), image, 0, false);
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
