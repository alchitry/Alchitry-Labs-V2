use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
};

use gpui_kit::{
    AnyElement, App, Bounds, DispatchPhase, Element, ElementId, Entity, GlobalElementId, Hitbox,
    HitboxBehavior, Hsla, InspectorElementId, IntoElement, LayoutId, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Rgba, ScrollEvent, Styled, Window, base::input::DisplayMap,
    base::input::EditorState, div, fill, point, px, relative, size,
};

use super::{
    SmoothScrollState,
    smooth_scroll::{smooth_scroll_editor_to_y, smooth_scroll_wheel},
};

pub(crate) const MINIMAP_SCALE: f64 = 0.08;
const MINIMAP_INK_TOP: f64 = 0.2;
const MINIMAP_INK_BOTTOM: f64 = 0.8;
const MINIMAP_INK_DENSITY: f64 = 0.55;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MinimapLineRun {
    pub(crate) start: f64,
    pub(crate) end: f64,
    pub(crate) color: Hsla,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MinimapModel {
    pub(crate) rows: Vec<Vec<MinimapLineRun>>,
    line_rows: Vec<usize>,
}

impl MinimapModel {
    pub(crate) fn row_for_line(&self, line: usize) -> usize {
        self.line_rows
            .get(line)
            .copied()
            .unwrap_or_else(|| self.rows.len().saturating_sub(1))
    }
}

#[derive(Default)]
pub(crate) struct MinimapState {
    cached_revision: Option<u64>,
    cached_foreground: Option<Hsla>,
    cached_display_map_version: Option<usize>,
    cached_display_row_count: Option<usize>,
    model: Option<Rc<MinimapModel>>,
    dragging: Rc<Cell<bool>>,
    drag_offset: Rc<Cell<f64>>,
    hovered: Rc<Cell<bool>>,
}

impl MinimapState {
    pub(crate) fn update(
        &mut self,
        revision: u64,
        text: &str,
        spans: &[(Range<usize>, Hsla)],
        foreground: Hsla,
        display_map: &DisplayMap,
    ) -> Rc<MinimapModel> {
        let display_map_version = display_map.version();
        let display_row_count = display_map.display_row_count();
        if self.cached_revision != Some(revision)
            || self.cached_foreground != Some(foreground)
            || self.cached_display_map_version != Some(display_map_version)
            || self.cached_display_row_count != Some(display_row_count)
        {
            let (row_ranges, line_rows) = display_row_ranges(text, display_map)
                .unwrap_or_else(|| plain_text_row_ranges(text));
            self.model = Some(Rc::new(build_minimap_model(
                text,
                spans,
                foreground,
                &row_ranges,
                line_rows,
            )));
            self.cached_revision = Some(revision);
            self.cached_foreground = Some(foreground);
            self.cached_display_map_version = Some(display_map_version);
            self.cached_display_row_count = Some(display_row_count);
        }
        self.model
            .as_ref()
            .cloned()
            .expect("minimap model built before use")
    }
}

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
        let mut column = 0usize;
        let mut previous: Option<(usize, usize, usize, Hsla)> = None;
        for (row_byte_offset, character) in row_text.char_indices() {
            let byte_offset = range.start + row_byte_offset;
            if character == '\t' {
                column = ((column / 4) + 1) * 4;
                continue;
            }
            if character.is_whitespace() {
                column += 1;
                continue;
            }
            while span_index < spans.len() && spans[span_index].0.end <= byte_offset {
                span_index += 1;
            }
            let color = spans
                .get(span_index)
                .filter(|(range, _)| range.start <= byte_offset && byte_offset < range.end)
                .map_or(foreground, |(_, color)| *color);
            match previous.take() {
                Some((_, start, end, previous_color))
                    if previous_color == color && end == column =>
                {
                    previous = Some((row_index, start, column + 1, previous_color));
                }
                Some((_, start, end, previous_color)) => {
                    rows[row_index].push(MinimapLineRun {
                        start: start as f64,
                        end: end as f64,
                        color: previous_color,
                    });
                    previous = Some((row_index, column, column + 1, color));
                }
                None => previous = Some((row_index, column, column + 1, color)),
            }
            column += 1;
        }
        if let Some((_, start, end, color)) = previous {
            rows[row_index].push(MinimapLineRun {
                start: start as f64,
                end: end as f64,
                color,
            });
        }
    }

    MinimapModel { rows, line_rows }
}

fn display_row_ranges(text: &str, display_map: &DisplayMap) -> Option<DisplayRowRanges> {
    let display_row_count = display_map.display_row_count();
    if display_row_count == 0 {
        return None;
    }

    let lines = text.split('\n').collect::<Vec<_>>();
    let mut line_ranges = Vec::with_capacity(lines.len());
    let mut line_start = 0;
    for (line_index, line) in lines.iter().enumerate() {
        let line_end = line_start + line.len();
        line_ranges.push(line_start..line_end);
        line_start = line_end + usize::from(line_index + 1 < lines.len());
    }

    let mut row_ranges = Vec::with_capacity(display_row_count);
    for row in 0..display_row_count {
        if display_map.is_spacer_row(row) {
            row_ranges.push(None);
            continue;
        }

        let line = display_map.display_row_to_buffer_line(row);
        let line_range = line_ranges.get(line)?.clone();
        let start = display_map.display_row_column_to_offset(row, 0);
        if start < line_range.start || start > line_range.end || start > text.len() {
            return None;
        }
        let next_row_same_line = ((row + 1)..display_row_count).find(|&next_row| {
            !display_map.is_spacer_row(next_row)
                && display_map.display_row_to_buffer_line(next_row) == line
        });
        let end = if let Some(next_row) = next_row_same_line {
            display_map.display_row_column_to_offset(next_row, 0)
        } else {
            line_range.end
        };
        if end < start || end > line_range.end || end > text.len() {
            return None;
        }
        row_ranges.push(Some(start..end));
    }

    let line_rows = (0..lines.len())
        .map(|line| display_map.buffer_line_to_display_row(line))
        .collect();
    Some((row_ranges, line_rows))
}

type DisplayRowRanges = (Vec<Option<Range<usize>>>, Vec<usize>);

fn plain_text_row_ranges(text: &str) -> (Vec<Option<Range<usize>>>, Vec<usize>) {
    let lines = text.split('\n').collect::<Vec<_>>();
    let mut ranges = Vec::with_capacity(lines.len());
    let mut line_rows = Vec::with_capacity(lines.len());
    let mut offset = 0;
    for (line_index, line) in lines.iter().enumerate() {
        ranges.push(Some(offset..offset + line.len()));
        line_rows.push(line_index);
        offset += line.len() + usize::from(line_index + 1 < lines.len());
    }
    (ranges, line_rows)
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

#[derive(Clone, Copy, Debug, PartialEq)]
struct MinimapPixelQuad {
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

fn rasterize_minimap(
    rects: &[MinimapInkRect],
    scale_factor: f64,
    clip: MinimapRect,
) -> Vec<MinimapPixelQuad> {
    if !scale_factor.is_finite()
        || scale_factor <= 0.0
        || ![clip.left, clip.top, clip.right, clip.bottom]
            .into_iter()
            .all(f64::is_finite)
        || clip.right <= clip.left
        || clip.bottom <= clip.top
    {
        return Vec::new();
    }

    let min_x = (clip.left * scale_factor).floor() as i64;
    let max_x = (clip.right * scale_factor).ceil() as i64;
    let min_y = (clip.top * scale_factor).floor() as i64;
    let max_y = (clip.bottom * scale_factor).ceil() as i64;
    let pixel_width = (max_x - min_x) as usize;
    if pixel_width == 0 || max_y <= min_y {
        return Vec::new();
    }

    let clipped_rects = rects
        .iter()
        .filter_map(|ink| {
            let rect = ink.rect;
            if ![rect.left, rect.top, rect.right, rect.bottom]
                .into_iter()
                .all(f64::is_finite)
            {
                return None;
            }
            let clipped = MinimapRect {
                left: rect.left.max(clip.left),
                top: rect.top.max(clip.top),
                right: rect.right.min(clip.right),
                bottom: rect.bottom.min(clip.bottom),
            };
            (clipped.right > clipped.left && clipped.bottom > clipped.top)
                .then(|| (clipped, ink.color.to_rgb()))
        })
        .collect::<Vec<_>>();

    let mut quads = Vec::new();
    for pixel_y in min_y..max_y {
        let pixel_top = pixel_y as f64 / scale_factor;
        let pixel_bottom = (pixel_y + 1) as f64 / scale_factor;
        let mut pixels = vec![MinimapPixelAccumulation::default(); pixel_width];

        for (rect, color) in &clipped_rects {
            let overlap_top = rect.top.max(pixel_top);
            let overlap_bottom = rect.bottom.min(pixel_bottom);
            if overlap_bottom <= overlap_top {
                continue;
            }
            let first_x = ((rect.left * scale_factor).floor() as i64).max(min_x);
            let end_x = ((rect.right * scale_factor).ceil() as i64).min(max_x);
            for pixel_x in first_x..end_x {
                let pixel_left = pixel_x as f64 / scale_factor;
                let pixel_right = (pixel_x + 1) as f64 / scale_factor;
                let overlap_left = rect.left.max(pixel_left);
                let overlap_right = rect.right.min(pixel_right);
                if overlap_right <= overlap_left {
                    continue;
                }

                let coverage = ((overlap_right - overlap_left)
                    * scale_factor
                    * (overlap_bottom - overlap_top)
                    * scale_factor)
                    .clamp(0.0, 1.0);
                let weight = coverage * f64::from(color.a.clamp(0.0, 1.0));
                let pixel = &mut pixels[(pixel_x - min_x) as usize];
                pixel.red += f64::from(color.r) * weight;
                pixel.green += f64::from(color.g) * weight;
                pixel.blue += f64::from(color.b) * weight;
                pixel.coverage += coverage;
                pixel.alpha += weight;
            }
        }

        let quantized = pixels
            .into_iter()
            .map(|pixel| {
                if pixel.alpha <= 0.0 {
                    return None;
                }
                let alpha = (pixel.coverage.min(1.0)
                    * (pixel.alpha / pixel.coverage)
                    * MINIMAP_INK_DENSITY)
                    .clamp(0.0, 1.0);
                let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                let color = Rgba {
                    r: f32::from(channel(pixel.red / pixel.alpha)) / 255.0,
                    g: f32::from(channel(pixel.green / pixel.alpha)) / 255.0,
                    b: f32::from(channel(pixel.blue / pixel.alpha)) / 255.0,
                    a: f32::from(channel(alpha)) / 255.0,
                };
                let key = [
                    channel(pixel.red / pixel.alpha),
                    channel(pixel.green / pixel.alpha),
                    channel(pixel.blue / pixel.alpha),
                    channel(alpha),
                ];
                Some((key, Hsla::from(color)))
            })
            .collect::<Vec<_>>();

        let mut run_start: Option<usize> = None;
        let mut run_color: Option<[u8; 4]> = None;
        for index in 0..=quantized.len() {
            let current = quantized.get(index).and_then(Option::as_ref);
            let key = current.map(|(key, _)| *key);
            if run_start.is_some() && key != run_color {
                let start = run_start.take().expect("run start exists");
                let color = quantized[start].as_ref().expect("run color exists").1;
                quads.push(MinimapPixelQuad {
                    rect: MinimapRect {
                        left: (min_x + start as i64) as f64 / scale_factor,
                        top: pixel_y as f64 / scale_factor,
                        right: (min_x + index as i64) as f64 / scale_factor,
                        bottom: pixel_bottom,
                    },
                    color,
                });
                run_color = None;
            }
            if run_start.is_none()
                && let Some((key, _)) = current
            {
                run_start = Some(index);
                run_color = Some(*key);
            }
        }
    }

    quads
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
    smooth: Rc<RefCell<SmoothScrollState>>,
    model: Rc<MinimapModel>,
    line_height: f64,
    char_advance: f64,
    content_height: f64,
    viewport_height: f64,
    scroll_y: f64,
    markers: Vec<(usize, Hsla)>,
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
        editor: &Entity<EditorState>,
        smooth: &Rc<RefCell<SmoothScrollState>>,
        model: Rc<MinimapModel>,
        line_height: f64,
        char_advance: f64,
        content_height: f64,
        viewport_height: f64,
        scroll_y: f64,
        markers: Vec<(usize, Hsla)>,
        background: Hsla,
        track: Hsla,
        thumb: Hsla,
        active_thumb: Hsla,
        state: &Rc<RefCell<MinimapState>>,
        on_hover_change: Rc<dyn Fn(&mut App)>,
    ) -> Self {
        Self {
            id: id.into(),
            editor: editor.clone(),
            smooth: smooth.clone(),
            model,
            line_height,
            char_advance,
            content_height,
            viewport_height,
            scroll_y,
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
        let geometry = MinimapGeometry::new(
            area_height,
            MINIMAP_SCALE,
            self.line_height,
            self.content_height,
            self.viewport_height,
            self.scroll_y,
        );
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

        let visible_rows = geometry.visible_rows(self.model.rows.len());
        let left = f64::from(f32::from(bounds.left()));
        let top = f64::from(f32::from(bounds.top()));
        let width = f64::from(f32::from(bounds.size.width));
        let row_height = geometry.line_px;
        let inset = 3.0;
        let content_left = left + inset;
        let content_right = (left + width - inset).max(content_left);
        let scroll_x = f64::from(f32::from(self.editor.read(cx).scroll_offset().x));
        let mut ink_rects = Vec::new();
        for row in visible_rows.clone() {
            let y = top + row as f64 * geometry.line_px - geometry.minimap_scroll;
            for run in &self.model.rows[row] {
                if let Some((x, end)) = minimap_run_span(
                    run.start,
                    run.end,
                    self.char_advance,
                    geometry.scale,
                    scroll_x,
                    content_left,
                    content_right,
                )
                .filter(|_| row_height > 0.0)
                {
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
        for quad in rasterize_minimap(
            &ink_rects,
            f64::from(window.scale_factor()),
            MinimapRect {
                left,
                top,
                right: left + width,
                bottom: top + area_height,
            },
        ) {
            window.paint_quad(fill(
                Bounds::new(
                    point(px(quad.rect.left as f32), px(quad.rect.top as f32)),
                    size(
                        px((quad.rect.right - quad.rect.left) as f32),
                        px((quad.rect.bottom - quad.rect.top) as f32),
                    ),
                ),
                quad.color,
            ));
        }
        for (row, color) in &self.markers {
            if visible_rows.contains(row) {
                let y = top + *row as f64 * geometry.line_px - geometry.minimap_scroll;
                window.paint_quad(fill(
                    Bounds::new(
                        point(px((left + width - 6.0) as f32), px(y as f32)),
                        size(px(4.0), px(row_height as f32)),
                    ),
                    *color,
                ));
            }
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

        let editor = self.editor.clone();
        let smooth = self.smooth.clone();
        let bounds_for_scroll = bounds;
        let hitbox_id = hitbox.id;
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !hitbox_id.should_handle_scroll(window) {
                return;
            }
            smooth_scroll_wheel(&editor, &smooth, event, false, window, cx);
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
            smooth_scroll_editor_to_y(
                &editor,
                &smooth,
                geometry.scroll_for_y(local_y, grab_offset),
                window,
                cx,
            );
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
                if smooth.borrow().is_animating() {
                    smooth_scroll_editor_to_y(&editor, &smooth, target_y, window, cx);
                } else {
                    smooth.borrow_mut().reset();
                    scroll_editor_to(&editor, target_y, cx);
                }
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

fn scroll_editor_to(editor: &Entity<EditorState>, scroll_y: f64, cx: &mut App) {
    editor.update(cx, |state, cx| {
        let offset = state.scroll_offset();
        state.set_scroll_offset(point(offset.x, px(scroll_y as f32)), cx);
        state.set_scroll_y_f64(scroll_y, cx);
    });
}

#[cfg(test)]
mod tests {
    use gpui_kit::hsla;

    use super::{
        MINIMAP_INK_DENSITY, MINIMAP_SCALE, MinimapGeometry, MinimapInkRect, MinimapRect,
        build_minimap_model, minimap_run_span, rasterize_minimap,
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

    fn minimap_clip(left: f64, top: f64, right: f64, bottom: f64) -> MinimapRect {
        MinimapRect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn rasterizer_applies_density_to_a_full_device_pixel() {
        let quads = rasterize_minimap(
            &[ink_rect(0.0, 0.0, 1.0, 1.0, hsla(0.0, 1.0, 0.5, 1.0))],
            1.0,
            minimap_clip(0.0, 0.0, 1.0, 1.0),
        );

        assert_eq!(quads.len(), 1);
        assert_eq!(quads[0].rect, minimap_clip(0.0, 0.0, 1.0, 1.0));
        assert!((f64::from(quads[0].color.to_rgb().a) - MINIMAP_INK_DENSITY).abs() < 0.005);
    }

    #[test]
    fn rasterizer_merges_adjacent_columns_with_the_same_quantized_color() {
        let quads = rasterize_minimap(
            &[ink_rect(0.0, 0.0, 2.0, 1.0, hsla(0.0, 1.0, 0.5, 1.0))],
            1.0,
            minimap_clip(0.0, 0.0, 2.0, 1.0),
        );

        assert_eq!(quads.len(), 1);
        assert_eq!(quads[0].rect, minimap_clip(0.0, 0.0, 2.0, 1.0));
    }

    #[test]
    fn rasterizer_softens_a_half_pixel_wide_run() {
        let quads = rasterize_minimap(
            &[ink_rect(0.0, 0.0, 0.5, 1.0, hsla(0.0, 1.0, 0.5, 1.0))],
            1.0,
            minimap_clip(0.0, 0.0, 1.0, 1.0),
        );

        assert_eq!(quads.len(), 1);
        assert_eq!(quads[0].rect, minimap_clip(0.0, 0.0, 1.0, 1.0));
        assert!((f64::from(quads[0].color.to_rgb().a) - MINIMAP_INK_DENSITY / 2.0).abs() < 0.005);
    }

    #[test]
    fn rasterizer_aligns_quads_to_device_pixels_at_high_dpi() {
        let quads = rasterize_minimap(
            &[ink_rect(0.5, 1.0, 1.0, 1.5, hsla(0.0, 1.0, 0.5, 1.0))],
            2.0,
            minimap_clip(0.0, 0.0, 2.0, 2.0),
        );

        assert_eq!(quads.len(), 1);
        assert_eq!(quads[0].rect, minimap_clip(0.5, 1.0, 1.0, 1.5));
    }

    #[test]
    fn rasterizer_mixes_overlapping_colors_and_caps_coverage() {
        let quads = rasterize_minimap(
            &[
                ink_rect(0.0, 0.0, 1.0, 1.0, hsla(0.0, 1.0, 0.5, 1.0)),
                ink_rect(0.0, 0.0, 1.0, 1.0, hsla(2.0 / 3.0, 1.0, 0.5, 1.0)),
            ],
            1.0,
            minimap_clip(0.0, 0.0, 1.0, 1.0),
        );

        assert_eq!(quads.len(), 1);
        let color = quads[0].color.to_rgb();
        assert!((color.r - 0.5).abs() < 0.01);
        assert!((color.b - 0.5).abs() < 0.01);
        assert!((f64::from(color.a) - MINIMAP_INK_DENSITY).abs() < 0.005);
    }

    #[test]
    fn rasterizer_returns_no_quads_for_empty_input_or_zero_scale() {
        let clip = minimap_clip(0.0, 0.0, 1.0, 1.0);
        assert!(rasterize_minimap(&[], 1.0, clip).is_empty());
        assert!(
            rasterize_minimap(
                &[ink_rect(0.0, 0.0, 1.0, 1.0, hsla(0.0, 1.0, 0.5, 1.0))],
                0.0,
                clip,
            )
            .is_empty()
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
}
