//! Alchitry `MultiSlider`: a rounded segmented selector with a spring-animated,
//! skewed parallelogram highlight (ported from Alchitry Labs V2's `MultiSlider.kt`).

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::Duration,
};

use gpui_base::{Spring, motion::spring};
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::ActiveTheme,
    prelude::FluentBuilder as _,
    *,
};

const SLIDER_HEIGHT_PX: f32 = 30.0;
const CORNER_RADIUS_PX: f32 = 8.0;
const SKEW_PX: f32 = 8.0;
const OPTION_PAD_X_PX: f32 = 14.0;
const OPTION_MIN_W_PX: f32 = 38.0;
const COMPACT_SLIDER_HEIGHT_PX: f32 = 24.0;
const COMPACT_CORNER_RADIUS_PX: f32 = 6.0;
const COMPACT_SKEW_PX: f32 = 6.0;
const COMPACT_OPTION_PAD_X_PX: f32 = 10.0;
const COMPACT_OPTION_MIN_W_PX: f32 = 28.0;
const THUMB_INSET_PX: f32 = 2.0;
const SLIDE_DURATION: Duration = Duration::from_millis(220);

pub(crate) struct MultiSliderOption<T> {
    pub(crate) value: T,
    pub(crate) label: SharedString,
    pub(crate) tooltip: Option<SharedString>,
    pub(crate) id: ElementId,
    pub(crate) aria_label: Option<SharedString>,
    pub(crate) inactive_color: Option<Hsla>,
}

impl<T> MultiSliderOption<T> {
    pub(crate) fn new(value: T, label: impl Into<SharedString>, id: impl Into<ElementId>) -> Self {
        Self {
            value,
            label: label.into(),
            tooltip: None,
            id: id.into(),
            aria_label: None,
            inactive_color: None,
        }
    }

    pub(crate) fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub(crate) fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub(crate) fn inactive_color(mut self, color: Option<Hsla>) -> Self {
        self.inactive_color = color;
        self
    }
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

/// Interpolates the highlight horizontal span `(x0, x1)` for a fractional `animated_index`
/// across variable-width option slots, smoothly shrinking/growing the highlight as it moves.
pub(crate) fn interpolate_slot_span(
    slots: &[(f32, f32)],
    animated_index: f32,
) -> Option<(f32, f32)> {
    if slots.is_empty() {
        return None;
    }
    if slots.len() == 1 {
        return Some(slots[0]);
    }
    let max_idx = (slots.len() - 1) as f32;
    let idx = animated_index.clamp(0.0, max_idx);
    let lo = (idx.floor() as usize).min(slots.len() - 1);
    let hi = (lo + 1).min(slots.len() - 1);
    let frac = idx - lo as f32;
    let x0 = slots[lo].0 + (slots[hi].0 - slots[lo].0) * frac;
    let x1 = slots[lo].1 + (slots[hi].1 - slots[lo].1) * frac;
    Some((x0, x1))
}

/// Computes the polygon vertices (in local coordinates `[0..width, 0..height]`)
/// of a skewed indicator covering `[x0..x1]` intersected cleanly with the rounded pill container.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_skew_indicator_points_for_span(
    width: f32,
    height: f32,
    x0: f32,
    x1: f32,
    left_offset: f32,
    right_offset: f32,
    skew: f32,
    radius: f32,
) -> Vec<(f32, f32)> {
    if width <= 0.0 || height <= 0.0 || x1 <= x0 {
        return Vec::new();
    }
    let half_skew = skew * 0.5;
    let tl_x = x0 + half_skew + left_offset;
    let bl_x = x0 - half_skew + left_offset;
    let tr_x = x1 + half_skew + right_offset;
    let br_x = x1 - half_skew + right_offset;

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

/// Computes the polygon vertices for equal-width slots (used as a fallback when
/// measured slot bounds are unavailable and by geometry unit tests).
#[cfg(test)]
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
    if count == 0 {
        return Vec::new();
    }
    let section_w = width / count as f32;
    let x0 = animated_index * section_w;
    compute_skew_indicator_points_for_span(
        width,
        height,
        x0,
        x0 + section_w,
        left_offset,
        right_offset,
        skew,
        radius,
    )
}

const MAX_CACHED_SKEW_PATHS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SkewPathCacheKey {
    origin_x_bits: u32,
    origin_y_bits: u32,
    inner_w_bits: u32,
    inner_h_bits: u32,
    inner_r_bits: u32,
    inset_bits: u32,
    skew_bits: u32,
    x0_bits: u32,
    x1_bits: u32,
    left_offset_bits: u32,
    right_offset_bits: u32,
    spread_bits: u32,
    dy_bits: u32,
}

thread_local! {
    static SKEW_PATH_CACHE: RefCell<HashMap<SkewPathCacheKey, Option<Path>>> =
        RefCell::new(HashMap::new());
}

#[allow(clippy::too_many_arguments)]
fn get_or_build_skew_path(
    origin_x: f32,
    origin_y: f32,
    inner_w: f32,
    inner_h: f32,
    inner_r: f32,
    inset: f32,
    skew: f32,
    x0: f32,
    x1: f32,
    left_offset: f32,
    right_offset: f32,
    spread: f32,
    dy: f32,
) -> Option<Path> {
    let key = SkewPathCacheKey {
        origin_x_bits: origin_x.to_bits(),
        origin_y_bits: origin_y.to_bits(),
        inner_w_bits: inner_w.to_bits(),
        inner_h_bits: inner_h.to_bits(),
        inner_r_bits: inner_r.to_bits(),
        inset_bits: inset.to_bits(),
        skew_bits: skew.to_bits(),
        x0_bits: x0.to_bits(),
        x1_bits: x1.to_bits(),
        left_offset_bits: left_offset.to_bits(),
        right_offset_bits: right_offset.to_bits(),
        spread_bits: spread.to_bits(),
        dy_bits: dy.to_bits(),
    };
    SKEW_PATH_CACHE.with(|cache| {
        if let Some(hit) = cache.borrow().get(&key) {
            return hit.clone();
        }
        let tx0 = (x0 - inset).clamp(0.0, inner_w);
        let tx1 = (x1 - inset).clamp(0.0, inner_w);
        let shell_h = inner_h + 2.0 * spread;
        let shell_skew = skew * (shell_h / inner_h);
        let pts = compute_skew_indicator_points_for_span(
            inner_w + 2.0 * spread,
            shell_h,
            tx0,
            tx1 + 2.0 * spread,
            left_offset,
            right_offset,
            shell_skew,
            inner_r + spread,
        );
        let built = if pts.len() < 3 {
            None
        } else {
            let base_x = origin_x + inset - spread;
            let base_y = origin_y + inset + dy - spread;
            let mut builder = PathBuilder::fill();
            builder.move_to(point(px(base_x + pts[0].0), px(base_y + pts[0].1)));
            for &(x, y) in &pts[1..] {
                builder.line_to(point(px(base_x + x), px(base_y + y)));
            }
            builder.close();
            builder.build().ok()
        };
        let mut map = cache.borrow_mut();
        if map.len() >= MAX_CACHED_SKEW_PATHS {
            map.clear();
        }
        map.insert(key, built.clone());
        built
    })
}

struct SkewIndicator {
    id: ElementId,
    count: usize,
    /// Window-coordinate `(left_x, right_x)` of each option child, populated during
    /// `prepaint` by the sibling option row's `on_children_prepainted` callback.
    measured_slots: Rc<RefCell<Vec<(f32, f32)>>>,
    animated_index: f32,
    indicator_opacity: f32,
    left_offset: f32,
    right_offset: f32,
    skew: f32,
    corner_radius: f32,
    inset_px: f32,
    is_dark: bool,
    disabled: bool,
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

        let inset = self.inset_px.min(width * 0.25).min(height * 0.25).max(0.0);
        let inner_w = (width - 2.0 * inset).max(0.0);
        let inner_h = (height - 2.0 * inset).max(0.0);
        let inner_r = (self.corner_radius - inset).max(2.0);
        if inner_w <= 0.0 || inner_h <= 0.0 {
            return;
        }

        let local_slots: Vec<(f32, f32)> = {
            let borrowed = self.measured_slots.borrow();
            if borrowed.len() == self.count && self.count > 0 {
                borrowed
                    .iter()
                    .map(|&(l, r)| (l - origin_x, r - origin_x))
                    .collect()
            } else {
                let count = self.count.max(1);
                let section_w = width / count as f32;
                (0..count)
                    .map(|i| (i as f32 * section_w, (i + 1) as f32 * section_w))
                    .collect()
            }
        };

        let paint_inset_skew = |x0: f32,
                                x1: f32,
                                left_offset: f32,
                                right_offset: f32,
                                spread: f32,
                                dy: f32,
                                color: Hsla,
                                window: &mut Window| {
            if let Some(path) = get_or_build_skew_path(
                origin_x,
                origin_y,
                inner_w,
                inner_h,
                inner_r,
                inset,
                self.skew,
                x0,
                x1,
                left_offset,
                right_offset,
                spread,
                dy,
            ) {
                window.paint_path(path, color);
            }
        };

        // Paint hovered slot highlight first so the raised accent thumb glides over it cleanly.
        if let Some(hovered) = self.hovered_index
            && let Some(&(hx0, hx1)) = local_slots.get(hovered)
        {
            let left_offset = if hovered == 0 { -self.skew * 0.5 } else { 0.0 };
            let right_offset = if hovered + 1 == self.count {
                self.skew * 0.5
            } else {
                0.0
            };
            paint_inset_skew(
                hx0,
                hx1,
                left_offset,
                right_offset,
                0.0,
                0.0,
                self.hover_color,
                window,
            );
        }

        if self.indicator_opacity > 0.01
            && let Some((x0, x1)) = interpolate_slot_span(&local_slots, self.animated_index)
        {
            let opacity = self.indicator_opacity.clamp(0.0, 1.0);
            if !self.disabled {
                // Multi-shell outer drop shadow following the exact skewed thumb
                // silhouette, matching `raised_button_shadow` elevation.
                const DARK_SHADOW_LAYERS: [(f32, f32, f32); 5] = [
                    (2.4, 2.0, 0.09),
                    (1.7, 1.7, 0.14),
                    (1.1, 1.3, 0.20),
                    (0.5, 1.0, 0.25),
                    (0.0, 0.7, 0.28),
                ];
                const LIGHT_SHADOW_LAYERS: [(f32, f32, f32); 5] = [
                    (2.4, 2.0, 0.03),
                    (1.7, 1.7, 0.05),
                    (1.1, 1.3, 0.07),
                    (0.5, 1.0, 0.09),
                    (0.0, 0.7, 0.11),
                ];
                let layers = if self.is_dark {
                    &DARK_SHADOW_LAYERS
                } else {
                    &LIGHT_SHADOW_LAYERS
                };
                for &(spread, dy, alpha) in layers {
                    paint_inset_skew(
                        x0,
                        x1,
                        self.left_offset,
                        self.right_offset,
                        spread,
                        dy,
                        black().alpha(crate::ui::scaled_shadow_alpha(alpha) * opacity),
                        window,
                    );
                }
            }

            let mut active_color = self.color;
            active_color.a *= opacity;
            paint_inset_skew(
                x0,
                x1,
                self.left_offset,
                self.right_offset,
                0.0,
                0.0,
                active_color,
                window,
            );
        }
    }
}

struct SelectionTracker {
    was_selected: Cell<bool>,
    last_index: Cell<usize>,
}

/// Configurable builder for the skewed segmented `MultiSlider`.
pub(crate) struct MultiSlider<T, F> {
    id: ElementId,
    options: Vec<MultiSliderOption<T>>,
    selected: Option<T>,
    compact: bool,
    full_width: bool,
    disabled: bool,
    stop_mouse_down_propagation: bool,
    on_change: F,
}

impl<T: Copy + PartialEq + 'static, F: Fn(T, &mut Window, &mut App) + Clone + 'static>
    MultiSlider<T, F>
{
    pub(crate) fn new(
        id: impl Into<ElementId>,
        options: Vec<MultiSliderOption<T>>,
        selected: T,
        on_change: F,
    ) -> Self {
        Self {
            id: id.into(),
            options,
            selected: Some(selected),
            compact: false,
            full_width: false,
            disabled: false,
            stop_mouse_down_propagation: false,
            on_change,
        }
    }

    /// Creates a slider whose active selection may be `None` (no highlight shown until
    /// an option matches, e.g. quick presets alongside a continuous input or multi-row groups).
    pub(crate) fn new_optional(
        id: impl Into<ElementId>,
        options: Vec<MultiSliderOption<T>>,
        selected: Option<T>,
        on_change: F,
    ) -> Self {
        Self {
            id: id.into(),
            options,
            selected,
            compact: false,
            full_width: false,
            disabled: false,
            stop_mouse_down_propagation: false,
            on_change,
        }
    }

    pub(crate) fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    pub(crate) fn full_width(mut self) -> Self {
        self.full_width = true;
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(crate) fn stop_mouse_down_propagation(mut self) -> Self {
        self.stop_mouse_down_propagation = true;
        self
    }

    pub(crate) fn render(self, window: &mut Window, cx: &mut App) -> AnyElement {
        let (height_px, corner_radius_px, skew_px, option_pad_x_px, option_min_w_px) =
            if self.compact {
                (
                    COMPACT_SLIDER_HEIGHT_PX,
                    COMPACT_CORNER_RADIUS_PX,
                    COMPACT_SKEW_PX,
                    COMPACT_OPTION_PAD_X_PX,
                    COMPACT_OPTION_MIN_W_PX,
                )
            } else {
                (
                    SLIDER_HEIGHT_PX,
                    CORNER_RADIUS_PX,
                    SKEW_PX,
                    OPTION_PAD_X_PX,
                    OPTION_MIN_W_PX,
                )
            };

        multi_slider_inner(
            self.id,
            self.options,
            self.selected,
            height_px,
            corner_radius_px,
            skew_px,
            option_pad_x_px,
            option_min_w_px,
            self.compact,
            self.full_width,
            self.disabled,
            self.stop_mouse_down_propagation,
            window,
            cx,
            self.on_change,
        )
    }
}

/// Renders a rounded segmented slider with variable-width options and an animated
/// skewed parallelogram highlight that smoothly adjusts its width as it slides.
pub(crate) fn multi_slider<T: Copy + PartialEq + 'static>(
    id: impl Into<ElementId>,
    options: Vec<MultiSliderOption<T>>,
    selected: T,
    window: &mut Window,
    cx: &mut App,
    on_change: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    MultiSlider::new(id, options, selected, on_change).render(window, cx)
}

/// Renders a compact (24 px, `text_xs`) segmented slider matching `Button::small()` / `Input::small()`.
pub(crate) fn multi_slider_compact<T: Copy + PartialEq + 'static>(
    id: impl Into<ElementId>,
    options: Vec<MultiSliderOption<T>>,
    selected: T,
    window: &mut Window,
    cx: &mut App,
    on_change: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    MultiSlider::new(id, options, selected, on_change)
        .compact()
        .render(window, cx)
}

#[allow(clippy::too_many_arguments)]
fn multi_slider_inner<T: Copy + PartialEq + 'static>(
    id: ElementId,
    options: Vec<MultiSliderOption<T>>,
    selected: Option<T>,
    height_px: f32,
    corner_radius_px: f32,
    skew_px: f32,
    option_pad_x_px: f32,
    option_min_w_px: f32,
    compact_text: bool,
    full_width: bool,
    disabled: bool,
    stop_mouse_down_propagation: bool,
    window: &mut Window,
    cx: &mut App,
    on_change: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let count = options.len().max(1);
    let selected_index =
        selected.and_then(|value| options.iter().position(|option| option.value == value));

    let tracker = window.use_keyed_state((id.clone(), "selection-tracker"), cx, |_, _| {
        SelectionTracker {
            was_selected: Cell::new(selected_index.is_some()),
            last_index: Cell::new(selected_index.unwrap_or(0)),
        }
    });
    let (target_index, snap_position) = {
        let t = tracker.read(cx);
        let prev_selected = t.was_selected.get();
        match selected_index {
            Some(idx) => {
                t.was_selected.set(true);
                t.last_index.set(idx);
                (idx, !prev_selected)
            }
            None => {
                t.was_selected.set(false);
                (t.last_index.get().min(count - 1), false)
            }
        }
    };

    let motion = Spring::new(SLIDE_DURATION).with_damping(1.0);
    let pos_motion = motion.with_travel(!snap_position);
    let animated_index = spring(
        (id.clone(), "index"),
        target_index as f32,
        pos_motion,
        window,
        cx,
    );
    let indicator_opacity = spring(
        (id.clone(), "opacity"),
        if selected_index.is_some() { 1.0 } else { 0.0 },
        motion,
        window,
        cx,
    );
    let left_offset = spring(
        (id.clone(), "left-skew"),
        if target_index == 0 {
            -skew_px * 0.5
        } else {
            0.0
        },
        pos_motion,
        window,
        cx,
    );
    let right_offset = spring(
        (id.clone(), "right-skew"),
        if target_index + 1 == count {
            skew_px * 0.5
        } else {
            0.0
        },
        pos_motion,
        window,
        cx,
    );

    let hovered_state =
        window.use_keyed_state((id.clone(), "hovered"), cx, |_, _| Cell::new(None::<usize>));
    let hovered_index = if disabled {
        hovered_state.read(cx).set(None);
        None
    } else {
        hovered_state.read(cx).get().filter(|&idx| idx < count)
    };

    let measured_slots: Rc<RefCell<Vec<(f32, f32)>>> =
        Rc::new(RefCell::new(Vec::with_capacity(count)));
    let slots_for_record = measured_slots.clone();

    let theme = cx.theme();
    let is_dark = theme.is_dark();
    let track_bg: Hsla = if is_dark {
        rgb(0x1f1f1f).into()
    } else {
        rgb(0xe2e4e9).into()
    };
    let highlight = theme.button_primary;
    let hover_highlight = theme.foreground.alpha(0.09);
    let active_fg = theme.button_primary_foreground;
    let inactive_fg = theme.muted_foreground;
    let hover_fg = theme.foreground;
    let container_inset_shadow = crate::ui::recessed_container_shadow(is_dark);

    let indicator_id = (id.clone(), "indicator");
    let indicator_aria = match (selected_index, hovered_index) {
        (Some(_), Some(hovered)) => format!("multi-slider:{animated_index:.3}:hover={hovered}"),
        (Some(_), None) => format!("multi-slider:{animated_index:.3}"),
        (None, Some(hovered)) => format!("multi-slider:none:hover={hovered}"),
        (None, None) => "multi-slider:none".to_owned(),
    };

    div()
        .id(id)
        .test_support()
        .aria_label(indicator_aria)
        .flex()
        .flex_row()
        .items_center()
        .when(full_width, |this| this.w_full())
        .when(!full_width, |this| this.flex_shrink_0())
        .when(disabled, |this| this.opacity(0.5))
        .h(px(height_px))
        .rounded(px(corner_radius_px))
        .bg(track_bg)
        .shadow(container_inset_shadow)
        .relative()
        .overflow_hidden()
        .child(div().absolute().inset_0().child(SkewIndicator {
            id: indicator_id.into(),
            count,
            measured_slots,
            animated_index,
            indicator_opacity,
            left_offset,
            right_offset,
            skew: skew_px,
            corner_radius: corner_radius_px,
            inset_px: THUMB_INSET_PX,
            is_dark,
            disabled,
            color: highlight,
            hovered_index,
            hover_color: hover_highlight,
        }))
        .child(
            div()
                .relative()
                .h_full()
                .when(full_width, |this| this.w_full())
                .flex()
                .flex_row()
                .items_center()
                .on_children_prepainted(move |children, _, _| {
                    let mut slots = slots_for_record.borrow_mut();
                    slots.clear();
                    slots.extend(children.iter().map(|bounds| {
                        let left = f32::from(bounds.origin.x);
                        let right = left + f32::from(bounds.size.width);
                        (left, right)
                    }));
                })
                .children(options.into_iter().enumerate().map(|(index, option)| {
                    let is_selected = selected_index == Some(index);
                    let value = option.value;
                    let on_change = on_change.clone();
                    let tooltip = option.tooltip;
                    let aria_label = option.aria_label;
                    let base_inactive_fg = option.inactive_color.unwrap_or(inactive_fg);
                    let hovered_state = hovered_state.clone();
                    div()
                        .id(option.id)
                        .test_support()
                        .when_some(aria_label, |this, aria| this.aria_label(aria))
                        .when(full_width, |this| this.flex_1().min_w_0().overflow_hidden())
                        .when(!full_width, |this| {
                            this.flex_shrink_0().min_w(px(option_min_w_px))
                        })
                        .h_full()
                        .px(px(option_pad_x_px))
                        .flex()
                        .items_center()
                        .justify_center()
                        .whitespace_nowrap()
                        .when(!disabled, |this| this.cursor_pointer())
                        .when(disabled, |this| this.cursor_not_allowed())
                        .when(compact_text, |this| this.text_xs().font_medium())
                        .when(!compact_text, |this| this.text_sm())
                        .when(is_selected, |this| this.text_color(active_fg))
                        .when(!is_selected, |this| {
                            this.text_color(base_inactive_fg).when(!disabled, |this| {
                                this.hover(move |this| this.text_color(hover_fg))
                            })
                        })
                        .when(!disabled, |this| {
                            this.on_hover(move |hovered, window, cx| {
                                let slot = hovered_state.read(cx);
                                let current = slot.get();
                                let next = if *hovered {
                                    Some(index)
                                } else if current == Some(index) {
                                    None
                                } else {
                                    current
                                };
                                if next != current {
                                    slot.set(next);
                                    window.refresh();
                                }
                            })
                        })
                        .when_some(tooltip, |this, text| {
                            this.tooltip(move |window, cx| {
                                crate::ui::labs_tooltip(text.clone(), window, cx)
                            })
                        })
                        .when(stop_mouse_down_propagation, |this| {
                            this.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        })
                        .when(!disabled, |this| {
                            this.on_click(move |_, window, cx| on_change(value, window, cx))
                        })
                        .child(option.label)
                })),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{compute_skew_indicator_points, interpolate_slot_span};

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

    #[test]
    fn interpolate_slot_span_grows_and_shrinks_smoothly_across_variable_widths() {
        let slots = [(0.0, 36.0), (36.0, 96.0), (96.0, 146.0), (146.0, 246.0)];
        assert_eq!(interpolate_slot_span(&slots, 0.0), Some((0.0, 36.0)));
        // Halfway between slot 0 (width 36) and slot 1 (width 60) -> width 48.
        let (l, r) = interpolate_slot_span(&slots, 0.5).unwrap();
        assert!((l - 18.0).abs() < 0.01 && (r - 66.0).abs() < 0.01);
        assert!(((r - l) - 48.0).abs() < 0.01);
        // Halfway between slot 1 (width 60) and slot 2 (width 50) -> width 55.
        let (l, r) = interpolate_slot_span(&slots, 1.5).unwrap();
        assert!((l - 66.0).abs() < 0.01 && (r - 121.0).abs() < 0.01);
        assert!(((r - l) - 55.0).abs() < 0.01);
        assert_eq!(interpolate_slot_span(&slots, 3.0), Some((146.0, 246.0)));
    }

    #[gpui_kit::test]
    fn optional_disabled_and_full_width_multi_slider_behave_as_expected(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use std::rc::Rc;

        use gpui_kit::{
            AppContext, Context, IntoElement, ParentElement, Render, Styled, Window, div, px,
            test::TestWindowExt,
        };

        use super::{MultiSlider, MultiSliderOption};

        struct Harness {
            optional_val: Option<u8>,
            disabled_val: u8,
            disabled_clicks: Rc<std::cell::Cell<usize>>,
        }

        impl Render for Harness {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let view = cx.weak_entity();
                let optional_slider = MultiSlider::new_optional(
                    "opt-slider",
                    vec![
                        MultiSliderOption::new(0u8, "Zero", "opt-0"),
                        MultiSliderOption::new(1u8, "One", "opt-1"),
                        MultiSliderOption::new(2u8, "Two", "opt-2"),
                    ],
                    self.optional_val,
                    move |val, _window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.optional_val = Some(val);
                            cx.notify();
                        });
                    },
                )
                .compact()
                .render(window, cx);

                let clicks = self.disabled_clicks.clone();
                let view2 = cx.weak_entity();
                let disabled_slider = MultiSlider::new(
                    "dis-slider",
                    vec![
                        MultiSliderOption::new(0u8, "A", "dis-0"),
                        MultiSliderOption::new(1u8, "B", "dis-1"),
                    ],
                    self.disabled_val,
                    move |val, _window, cx| {
                        clicks.set(clicks.get() + 1);
                        let _ = view2.update(cx, |this, cx| {
                            this.disabled_val = val;
                            cx.notify();
                        });
                    },
                )
                .compact()
                .disabled(true)
                .render(window, cx);

                let full_slider = MultiSlider::new(
                    "full-slider",
                    vec![
                        MultiSliderOption::new(0u8, "Left", "full-0"),
                        MultiSliderOption::new(1u8, "Right", "full-1"),
                    ],
                    0u8,
                    |_, _, _| {},
                )
                .compact()
                .full_width()
                .render(window, cx);

                div()
                    .p_4()
                    .w(px(332.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(optional_slider)
                    .child(disabled_slider)
                    .child(full_slider)
            }
        }

        cx.update(gpui_kit::init);
        let disabled_clicks = Rc::new(std::cell::Cell::new(0));
        let clicks_clone = disabled_clicks.clone();
        let window = cx.add_window(move |_, _| Harness {
            optional_val: None,
            disabled_val: 0,
            disabled_clicks: clicks_clone,
        });

        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);

            // Optional slider starts unselected with "multi-slider:none".
            assert_eq!(window.find("opt-slider").label(), Some("multi-slider:none"));
            // Clicking option 2 snaps immediately to index 2 (rather than sliding from 0).
            window.click("opt-2", cx);
            window.render_frame(cx);
            assert!(
                window
                    .find("opt-slider")
                    .label()
                    .is_some_and(|label| label.starts_with("multi-slider:2.000")),
                "unexpected opt-slider label: {:?}",
                window.find("opt-slider").label()
            );

            // Disabled slider ignores clicks and suppresses hover state.
            window.click("dis-1", cx);
            window.render_frame(cx);
            assert_eq!(disabled_clicks.get(), 0);
            assert_eq!(
                window.find("dis-slider").label(),
                Some("multi-slider:0.000")
            );

            // Full-width slider spans the 300px container and splits options evenly.
            let full_bounds = window.find("full-slider").bounds();
            let left_bounds = window.find("full-0").bounds();
            let right_bounds = window.find("full-1").bounds();
            assert!((f32::from(full_bounds.size.width) - 300.0).abs() < 1.0);
            assert!(
                (f32::from(left_bounds.size.width) - f32::from(right_bounds.size.width)).abs()
                    < 1.0
            );
        })
        .unwrap();
    }
}
