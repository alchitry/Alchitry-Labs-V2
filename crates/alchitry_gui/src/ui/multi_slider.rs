//! Alchitry `MultiSlider`: a rounded segmented selector with a spring-animated,
//! skewed parallelogram highlight (ported from Alchitry Labs V2's `MultiSlider.kt`).

use std::time::Duration;

use gpui_base::{Spring, motion::spring};
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{ActiveTheme, tooltip::Tooltip},
    prelude::FluentBuilder as _,
    *,
};

const SLIDER_HEIGHT_PX: f32 = 30.0;
const CORNER_RADIUS_PX: f32 = 8.0;
const SKEW_PX: f32 = 8.0;
const COMPACT_SLIDER_HEIGHT_PX: f32 = 24.0;
const COMPACT_CORNER_RADIUS_PX: f32 = 6.0;
const COMPACT_SKEW_PX: f32 = 6.0;
const SLIDE_DURATION: Duration = Duration::from_millis(220);

pub(crate) struct MultiSliderOption<T> {
    pub(crate) value: T,
    pub(crate) label: SharedString,
    pub(crate) tooltip: Option<SharedString>,
    pub(crate) id: ElementId,
}

/// Computes the horizontal bounds `(left_x, right_x)` of a rounded rectangle
/// `[0..width, 0..height]` with corner radius `radius` at vertical coordinate `y`.
fn pill_x_bounds(y: f32, width: f32, height: f32, radius: f32) -> (f32, f32) {
    let r = radius.min(height * 0.5).min(width * 0.5).max(0.0);
    let inset = if y < r {
        let dy = r - y;
        r - (r * r - dy * dy).max(0.0).sqrt()
    } else if y > height - r {
        let dy = y - (height - r);
        r - (r * r - dy * dy).max(0.0).sqrt()
    } else {
        0.0
    };
    (inset, (width - inset).max(inset))
}

/// Computes the polygon vertices (in local coordinates `[0..width, 0..height]`)
/// of the sliding skewed indicator intersected cleanly with the rounded pill container.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_skew_indicator_points(
    width: f32,
    height: f32,
    count: usize,
    animated_index: f32,
    left_offset: f32,
    right_offset: f32,
    skew: f32,
    radius: f32,
) -> Vec<(f32, f32)> {
    if width <= 0.0 || height <= 0.0 || count == 0 {
        return Vec::new();
    }
    let section_w = width / count as f32;
    let half_skew = skew * 0.5;
    let x0 = animated_index * section_w;
    let tl_x = x0 + half_skew + left_offset;
    let bl_x = x0 - half_skew + left_offset;
    let tr_x = x0 + section_w + half_skew + right_offset;
    let br_x = x0 + section_w - half_skew + right_offset;

    let r = radius.min(height * 0.5).min(width * 0.5).max(0.0);
    const ARC_STEPS: usize = 12;
    let mut ys = Vec::with_capacity(ARC_STEPS * 2 + 2);
    for step in 0..=ARC_STEPS {
        ys.push(r * (step as f32 / ARC_STEPS as f32));
    }
    for step in 0..=ARC_STEPS {
        let y = (height - r) + r * (step as f32 / ARC_STEPS as f32);
        if ys.last().is_none_or(|&prev| (y - prev).abs() > 1e-4) {
            ys.push(y);
        }
    }

    let mut right_edge = Vec::with_capacity(ys.len());
    let mut left_edge = Vec::with_capacity(ys.len());
    for y in ys {
        let t = (y / height).clamp(0.0, 1.0);
        let (pill_l, pill_r) = pill_x_bounds(y, width, height, r);
        let l = (tl_x + (bl_x - tl_x) * t).max(pill_l).min(pill_r);
        let rx = (tr_x + (br_x - tr_x) * t).min(pill_r).max(pill_l);
        if rx > l + 0.01 {
            left_edge.push((l, y));
            right_edge.push((rx, y));
        }
    }

    if right_edge.len() < 2 {
        return Vec::new();
    }
    let mut polygon = Vec::with_capacity(right_edge.len() + left_edge.len());
    polygon.extend(right_edge);
    polygon.extend(left_edge.into_iter().rev());
    polygon
}

struct SkewIndicator {
    id: ElementId,
    count: usize,
    animated_index: f32,
    left_offset: f32,
    right_offset: f32,
    skew: f32,
    corner_radius: f32,
    color: Hsla,
    hovered_index: Option<usize>,
    hover_color: Hsla,
}

impl Element for SkewIndicator {
    type RequestLayoutState = ();
    type PrepaintState = ();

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
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        _: &mut App,
    ) {
        if !bounds.intersects(&window.content_mask().bounds) {
            return;
        }
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        let origin_x = f32::from(bounds.origin.x);
        let origin_y = f32::from(bounds.origin.y);

        let paint_skew_slot =
            |index: f32, left_offset: f32, right_offset: f32, color: Hsla, window: &mut Window| {
                let pts = compute_skew_indicator_points(
                    width,
                    height,
                    self.count,
                    index,
                    left_offset,
                    right_offset,
                    self.skew,
                    self.corner_radius,
                );
                if pts.len() < 3 {
                    return;
                }
                let mut builder = PathBuilder::fill();
                builder.move_to(point(px(origin_x + pts[0].0), px(origin_y + pts[0].1)));
                for &(x, y) in &pts[1..] {
                    builder.line_to(point(px(origin_x + x), px(origin_y + y)));
                }
                builder.close();
                if let Ok(path) = builder.build() {
                    window.paint_path(path, color);
                }
            };

        // Paint hovered slot highlight first so the sliding accent indicator glides over it cleanly.
        if let Some(hovered) = self.hovered_index {
            let left_offset = if hovered == 0 { -self.skew * 0.5 } else { 0.0 };
            let right_offset = if hovered + 1 == self.count {
                self.skew * 0.5
            } else {
                0.0
            };
            paint_skew_slot(
                hovered as f32,
                left_offset,
                right_offset,
                self.hover_color,
                window,
            );
        }

        paint_skew_slot(
            self.animated_index,
            self.left_offset,
            self.right_offset,
            self.color,
            window,
        );
    }
}

/// Renders a rounded segmented slider with an animated skewed parallelogram highlight.
pub(crate) fn multi_slider<T: Copy + PartialEq + 'static>(
    id: impl Into<ElementId>,
    options: Vec<MultiSliderOption<T>>,
    selected: T,
    width: Pixels,
    window: &mut Window,
    cx: &mut App,
    on_change: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    multi_slider_inner(
        id.into(),
        options,
        selected,
        width,
        SLIDER_HEIGHT_PX,
        CORNER_RADIUS_PX,
        SKEW_PX,
        false,
        window,
        cx,
        on_change,
    )
}

/// Renders a compact (24 px, `text_xs`) segmented slider matching `Button::small()` / `Input::small()`.
pub(crate) fn multi_slider_compact<T: Copy + PartialEq + 'static>(
    id: impl Into<ElementId>,
    options: Vec<MultiSliderOption<T>>,
    selected: T,
    width: Pixels,
    window: &mut Window,
    cx: &mut App,
    on_change: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    multi_slider_inner(
        id.into(),
        options,
        selected,
        width,
        COMPACT_SLIDER_HEIGHT_PX,
        COMPACT_CORNER_RADIUS_PX,
        COMPACT_SKEW_PX,
        true,
        window,
        cx,
        on_change,
    )
}

#[allow(clippy::too_many_arguments)]
fn multi_slider_inner<T: Copy + PartialEq + 'static>(
    id: ElementId,
    options: Vec<MultiSliderOption<T>>,
    selected: T,
    width: Pixels,
    height_px: f32,
    corner_radius_px: f32,
    skew_px: f32,
    compact_text: bool,
    window: &mut Window,
    cx: &mut App,
    on_change: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let count = options.len().max(1);
    let selected_index = options
        .iter()
        .position(|option| option.value == selected)
        .unwrap_or(0);

    let motion = Spring::new(SLIDE_DURATION).with_damping(1.0);
    let animated_index = spring(
        (id.clone(), "index"),
        selected_index as f32,
        motion,
        window,
        cx,
    );
    let left_offset = spring(
        (id.clone(), "left-skew"),
        if selected_index == 0 {
            -skew_px * 0.5
        } else {
            0.0
        },
        motion,
        window,
        cx,
    );
    let right_offset = spring(
        (id.clone(), "right-skew"),
        if selected_index + 1 == count {
            skew_px * 0.5
        } else {
            0.0
        },
        motion,
        window,
        cx,
    );

    let hovered_state = window.use_keyed_state((id.clone(), "hovered"), cx, |_, _| None::<usize>);
    let hovered_index = (*hovered_state.read(cx)).filter(|&idx| idx < count);

    let theme = cx.theme();
    let track_bg = theme.muted;
    let highlight = theme.button_primary;
    let hover_highlight = theme.foreground.alpha(0.09);
    let active_fg = theme.button_primary_foreground;
    let inactive_fg = theme.muted_foreground;
    let hover_fg = theme.foreground;

    let indicator_id = (id.clone(), "indicator");
    let indicator_aria = match hovered_index {
        Some(hovered) => format!("multi-slider:{animated_index:.3}:hover={hovered}"),
        None => format!("multi-slider:{animated_index:.3}"),
    };

    div()
        .id(id)
        .test_support()
        .aria_label(indicator_aria)
        .w(width)
        .h(px(height_px))
        .rounded(px(corner_radius_px))
        .bg(track_bg)
        .relative()
        .overflow_hidden()
        .child(div().absolute().inset_0().child(SkewIndicator {
            id: indicator_id.into(),
            count,
            animated_index,
            left_offset,
            right_offset,
            skew: skew_px,
            corner_radius: corner_radius_px,
            color: highlight,
            hovered_index,
            hover_color: hover_highlight,
        }))
        .child(
            div()
                .relative()
                .size_full()
                .flex()
                .flex_row()
                .items_center()
                .children(options.into_iter().enumerate().map(|(index, option)| {
                    let is_selected = index == selected_index;
                    let value = option.value;
                    let on_change = on_change.clone();
                    let tooltip = option.tooltip;
                    let hovered_state = hovered_state.clone();
                    div()
                        .id(option.id)
                        .test_support()
                        .flex_1()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .when(compact_text, |this| this.text_xs().font_medium())
                        .when(!compact_text, |this| this.text_sm())
                        .when(is_selected, |this| this.text_color(active_fg))
                        .when(!is_selected, |this| {
                            this.text_color(inactive_fg)
                                .hover(move |this| this.text_color(hover_fg))
                        })
                        .on_hover(move |hovered, window, cx| {
                            let current = *hovered_state.read(cx);
                            let next = if *hovered {
                                Some(index)
                            } else if current == Some(index) {
                                None
                            } else {
                                current
                            };
                            if next != current {
                                hovered_state.update(cx, |slot, _| *slot = next);
                                window.refresh();
                            }
                        })
                        .when_some(tooltip, |this, text| {
                            this.tooltip(move |window, cx| {
                                Tooltip::new(text.clone()).build(window, cx)
                            })
                        })
                        .on_click(move |_, window, cx| on_change(value, window, cx))
                        .child(option.label)
                })),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::compute_skew_indicator_points;

    #[test]
    fn first_option_rounds_left_corners_and_slants_right_edge() {
        let pts = compute_skew_indicator_points(120.0, 30.0, 3, 0.0, -4.0, 0.0, 8.0, 8.0);
        assert!(pts.len() >= 10);
        // Right edge at y=0 should be section_w + 4 = 44.0, and at y=30 should be section_w - 4 = 36.0.
        let top_right = pts.iter().find(|&&(_, y)| y < 0.01).unwrap().0;
        let bot_right = pts
            .iter()
            .find(|&&(_, y)| (y - 30.0).abs() < 0.01)
            .unwrap()
            .0;
        assert!((top_right - 44.0).abs() < 0.01, "top_right={top_right}");
        assert!((bot_right - 36.0).abs() < 0.01, "bot_right={bot_right}");

        // Left edge at y=0 is inset by radius (8.0) and reaches 0.0 in the middle (y=15).
        let top_left = pts.iter().rev().find(|&&(_, y)| y < 0.01).unwrap().0;
        let mid_left = pts
            .iter()
            .rev()
            .find(|&&(_, y)| (y - 8.0).abs() < 0.1)
            .unwrap()
            .0;
        assert!((top_left - 8.0).abs() < 0.01, "top_left={top_left}");
        assert!(mid_left.abs() < 0.01, "mid_left={mid_left}");
    }

    #[test]
    fn middle_option_has_parallel_slanted_edges() {
        let pts = compute_skew_indicator_points(120.0, 30.0, 3, 1.0, 0.0, 0.0, 8.0, 8.0);
        let top_right = pts.iter().find(|&&(_, y)| y < 0.01).unwrap().0;
        let bot_right = pts
            .iter()
            .find(|&&(_, y)| (y - 30.0).abs() < 0.01)
            .unwrap()
            .0;
        let top_left = pts.iter().rev().find(|&&(_, y)| y < 0.01).unwrap().0;
        let bot_left = pts
            .iter()
            .rev()
            .find(|&&(_, y)| (y - 30.0).abs() < 0.01)
            .unwrap()
            .0;
        assert!((top_left - 44.0).abs() < 0.01);
        assert!((bot_left - 36.0).abs() < 0.01);
        assert!((top_right - 84.0).abs() < 0.01);
        assert!((bot_right - 76.0).abs() < 0.01);
    }

    #[test]
    fn last_option_slants_left_edge_and_rounds_right_corners() {
        let pts = compute_skew_indicator_points(120.0, 30.0, 3, 2.0, 0.0, 4.0, 8.0, 8.0);
        let top_right = pts.iter().find(|&&(_, y)| y < 0.01).unwrap().0;
        let mid_right = pts.iter().find(|&&(_, y)| (y - 8.0).abs() < 0.1).unwrap().0;
        let top_left = pts.iter().rev().find(|&&(_, y)| y < 0.01).unwrap().0;
        let bot_left = pts
            .iter()
            .rev()
            .find(|&&(_, y)| (y - 30.0).abs() < 0.01)
            .unwrap()
            .0;
        assert!((top_right - 112.0).abs() < 0.01, "top_right={top_right}");
        assert!((mid_right - 120.0).abs() < 0.01, "mid_right={mid_right}");
        assert!((top_left - 84.0).abs() < 0.01);
        assert!((bot_left - 76.0).abs() < 0.01);
    }
}
