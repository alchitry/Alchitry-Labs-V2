use std::{cell::RefCell, rc::Rc, time::Instant};

use gpui_kit::{
    AnyElement, App, Bounds, Context, DispatchPhase, Element, ElementId, Entity, EntityId,
    GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId, IntoElement, LayoutId,
    ScrollDelta, ScrollEvent, ScrollHandle, WeakEntity, Window, base::input::InputEditorStyle,
    component::input::EditorState, fill, point, px, size,
};

const SMOOTH_SCROLL_TAU_SECS: f64 = 0.048;
const INITIAL_STEP_SECS: f64 = 1.0 / 60.0;
const MAX_FRAME_DT_SECS: f64 = 0.05;
const SETTLE_EPSILON_PX: f64 = 0.25;
const EXTERNAL_SCROLL_EPSILON_PX: f64 = 0.75;
pub(crate) type LineBands = Rc<dyn Fn(&App) -> Vec<(usize, Hsla)>>;
pub(crate) type ScrollabilityChanged = Rc<dyn Fn(bool, &mut Window, &mut App)>;
pub(crate) type EditorStyle = Rc<dyn Fn(&App) -> InputEditorStyle>;

#[derive(Default)]
pub(crate) struct SmoothScrollState {
    animating: bool,
    scheduled_next_frame: bool,
    pending_prepaint: bool,
    last_step_at: Option<Instant>,
    current_x: f64,
    current_y: f64,
    target_x: f64,
    target_y: f64,
    last_applied_x: f64,
    last_applied_y: f64,
}

impl SmoothScrollState {
    pub(crate) fn is_animating(&self) -> bool {
        self.animating
    }

    pub(crate) fn last_applied_offset(&self) -> (f64, f64) {
        (self.last_applied_x, self.last_applied_y)
    }

    pub(crate) fn reset(&mut self) {
        self.animating = false;
        self.pending_prepaint = false;
        self.last_step_at = None;
    }

    pub(crate) fn clear_pending_prepaint(&mut self) {
        self.pending_prepaint = false;
    }

    fn has_remaining_distance(&self) -> bool {
        (self.target_x - self.current_x).abs() >= SETTLE_EPSILON_PX
            || (self.target_y - self.current_y).abs() >= SETTLE_EPSILON_PX
    }

    fn advance_by(&mut self, dt: f64) {
        let alpha = 1.0 - (-dt / SMOOTH_SCROLL_TAU_SECS).exp();
        self.current_x += (self.target_x - self.current_x) * alpha;
        self.current_y += (self.target_y - self.current_y) * alpha;
        if (self.target_x - self.current_x).abs() < SETTLE_EPSILON_PX {
            self.current_x = self.target_x;
        }
        if (self.target_y - self.current_y).abs() < SETTLE_EPSILON_PX {
            self.current_y = self.target_y;
        }
    }

    fn sync_with_actual(&mut self, actual_x: f64, actual_y: f64) {
        if !self.animating {
            self.current_x = actual_x;
            self.current_y = actual_y;
            self.target_x = actual_x;
            self.target_y = actual_y;
        } else if !self.pending_prepaint {
            if (actual_x - self.last_applied_x).abs() > EXTERNAL_SCROLL_EPSILON_PX {
                self.current_x = actual_x;
                self.target_x = actual_x;
            }
            if (actual_y - self.last_applied_y).abs() > EXTERNAL_SCROLL_EPSILON_PX {
                self.current_y = actual_y;
                self.target_y = actual_y;
            }
        }
    }

    pub(crate) fn animate_to_y(
        &mut self,
        target_y: f64,
        actual_x: f64,
        actual_y: f64,
        min_y: f64,
        now: Instant,
    ) -> (f64, f64, bool) {
        self.sync_with_actual(actual_x, actual_y);
        let target_y = target_y.clamp(min_y, 0.0);
        let dy = target_y - self.target_y;
        self.accumulate_wheel_delta(0.0, dy, actual_x, actual_y, min_y, now)
    }

    pub(crate) fn accumulate_wheel_delta(
        &mut self,
        dx: f64,
        dy: f64,
        actual_x: f64,
        actual_y: f64,
        min_y: f64,
        now: Instant,
    ) -> (f64, f64, bool) {
        self.accumulate_wheel_delta_clamped(
            dx,
            dy,
            actual_x,
            actual_y,
            f64::NEG_INFINITY,
            min_y,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn accumulate_wheel_delta_clamped(
        &mut self,
        dx: f64,
        dy: f64,
        actual_x: f64,
        actual_y: f64,
        min_x: f64,
        min_y: f64,
        now: Instant,
    ) -> (f64, f64, bool) {
        self.sync_with_actual(actual_x, actual_y);

        self.target_x = (self.target_x + dx).clamp(min_x, 0.0);
        self.target_y = (self.target_y + dy).clamp(min_y, 0.0);
        self.current_x = self.current_x.clamp(min_x, 0.0);
        self.current_y = self.current_y.clamp(min_y, 0.0);

        let dt = if !self.animating {
            INITIAL_STEP_SECS
        } else {
            self.last_step_at
                .map(|last| now.saturating_duration_since(last).as_secs_f64())
                .unwrap_or(0.0)
                .clamp(0.0, MAX_FRAME_DT_SECS)
        };
        self.last_step_at = Some(now);

        if dt > 0.0 {
            self.advance_by(dt);
        }
        self.current_x = self.current_x.clamp(min_x, 0.0);
        self.current_y = self.current_y.clamp(min_y, 0.0);

        self.animating = self.has_remaining_distance();
        if !self.animating {
            self.current_x = self.target_x;
            self.current_y = self.target_y;
            self.last_step_at = None;
        }

        self.last_applied_x = f64::from(f32::from(px(self.current_x as f32)));
        self.last_applied_y = self.current_y;
        self.pending_prepaint = true;
        (self.current_x, self.current_y, self.animating)
    }

    fn step_clamped(
        &mut self,
        actual_x: f64,
        actual_y: f64,
        min_x: f64,
        min_y: f64,
        now: Instant,
    ) -> (Option<(f64, f64)>, bool) {
        if !self.animating {
            return (None, false);
        }

        if !self.pending_prepaint {
            if (actual_x - self.last_applied_x).abs() > EXTERNAL_SCROLL_EPSILON_PX {
                self.current_x = actual_x;
                self.target_x = actual_x;
            }
            if (actual_y - self.last_applied_y).abs() > EXTERNAL_SCROLL_EPSILON_PX {
                self.current_y = actual_y;
                self.target_y = actual_y;
            }
        }

        self.target_x = self.target_x.clamp(min_x, 0.0);
        self.target_y = self.target_y.clamp(min_y, 0.0);
        self.current_x = self.current_x.clamp(min_x, 0.0);
        self.current_y = self.current_y.clamp(min_y, 0.0);

        if !self.has_remaining_distance() {
            self.reset();
            return (None, false);
        }

        let dt = self
            .last_step_at
            .map(|last| now.saturating_duration_since(last).as_secs_f64())
            .unwrap_or(INITIAL_STEP_SECS)
            .clamp(0.0, MAX_FRAME_DT_SECS);
        self.last_step_at = Some(now);

        let applied = if dt > 0.0 {
            self.advance_by(dt);
            self.current_x = self.current_x.clamp(min_x, 0.0);
            self.current_y = self.current_y.clamp(min_y, 0.0);
            self.last_applied_x = f64::from(f32::from(px(self.current_x as f32)));
            self.last_applied_y = self.current_y;
            self.pending_prepaint = true;
            Some((self.current_x, self.current_y))
        } else {
            None
        };

        let keep_going = self.has_remaining_distance();
        if !keep_going {
            self.animating = false;
            self.last_step_at = None;
        }
        (applied, keep_going)
    }

    pub(crate) fn step_editor(
        &mut self,
        state: &mut EditorState,
        now: Instant,
        cx: &mut Context<EditorState>,
    ) -> bool {
        let actual_x = f64::from(f32::from(state.scroll_offset().x));
        let actual_y = state.scroll_y_f64();
        let content_height = state.content_height_f64();
        let viewport_height = f64::from(f32::from(state.input_bounds().size.height));
        let min_y = -(content_height - viewport_height).max(0.0);

        let (applied, keep_going) =
            self.step_clamped(actual_x, actual_y, f64::NEG_INFINITY, min_y, now);
        if let Some((next_x, next_y)) = applied {
            state.set_scroll_offset(point(px(next_x as f32), px(next_y as f32)), cx);
            state.set_scroll_y_f64(next_y, cx);
        }
        keep_going
    }

    pub(crate) fn step_scroll_handle(
        &mut self,
        scroll_handle: &ScrollHandle,
        now: Instant,
    ) -> (bool, bool) {
        let current = scroll_handle.offset();
        let max_offset = scroll_handle.max_offset();
        let actual_x = f64::from(f32::from(current.x));
        let actual_y = f64::from(f32::from(current.y));
        let min_x = -f64::from(f32::from(max_offset.x));
        let min_y = -f64::from(f32::from(max_offset.y));

        let (applied, keep_going) = self.step_clamped(actual_x, actual_y, min_x, min_y, now);
        if let Some((next_x, next_y)) = applied {
            scroll_handle.set_offset(point(px(next_x as f32), px(next_y as f32)));
            (true, keep_going)
        } else {
            (false, keep_going)
        }
    }
}

fn ensure_next_frame(
    smooth: Rc<RefCell<SmoothScrollState>>,
    editor: WeakEntity<EditorState>,
    window: &Window,
) {
    {
        let mut state = smooth.borrow_mut();
        if !state.animating || state.scheduled_next_frame {
            return;
        }
        state.scheduled_next_frame = true;
    }

    let smooth_for_cb = smooth.clone();
    window.on_next_frame(move |window, cx| {
        {
            let mut state = smooth_for_cb.borrow_mut();
            state.scheduled_next_frame = false;
            if !state.animating {
                return;
            }
        }
        let Some(editor_entity) = editor.upgrade() else {
            smooth_for_cb.borrow_mut().reset();
            return;
        };
        if cx.reduce_motion() {
            let (tx, ty) = {
                let mut state = smooth_for_cb.borrow_mut();
                let target = (state.target_x, state.target_y);
                state.reset();
                target
            };
            editor_entity.update(cx, |state, cx| {
                state.set_scroll_offset(point(px(tx as f32), px(ty as f32)), cx);
                state.set_scroll_y_f64(ty, cx);
            });
            return;
        }

        let now = cx.background_executor().now();
        let keep_going = editor_entity.update(cx, |state, cx| {
            smooth_for_cb.borrow_mut().step_editor(state, now, cx)
        });
        if keep_going {
            ensure_next_frame(smooth_for_cb, editor, window);
        }
    });
}

pub(crate) struct SmoothScrollEditor {
    id: ElementId,
    editor: Entity<EditorState>,
    smooth: Rc<RefCell<SmoothScrollState>>,
    line_bands: Option<LineBands>,
    on_scrollability: Option<ScrollabilityChanged>,
    editor_style: Option<EditorStyle>,
    child: AnyElement,
}

impl SmoothScrollEditor {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        editor: &Entity<EditorState>,
        smooth: &Rc<RefCell<SmoothScrollState>>,
        child: impl IntoElement,
    ) -> Self {
        Self {
            id: id.into(),
            editor: editor.clone(),
            smooth: smooth.clone(),
            line_bands: None,
            on_scrollability: None,
            editor_style: None,
            child: child.into_any_element(),
        }
    }

    pub(crate) fn line_bands(mut self, line_bands: LineBands) -> Self {
        self.line_bands = Some(line_bands);
        self
    }

    pub(crate) fn on_scrollability(mut self, callback: ScrollabilityChanged) -> Self {
        self.on_scrollability = Some(callback);
        self
    }

    pub(crate) fn editor_style(
        mut self,
        editor_style: EditorStyle,
    ) -> Self {
        self.editor_style = Some(editor_style);
        self
    }
}

pub(crate) fn can_scroll_vertically(content_height: f64, viewport_height: f64) -> bool {
    viewport_height > 0.0 && content_height > viewport_height + 0.5
}

pub(crate) fn band_side_strips(
    outer: Bounds<gpui_kit::Pixels>,
    row_bounds: Bounds<gpui_kit::Pixels>,
) -> Vec<Bounds<gpui_kit::Pixels>> {
    let visible_top = row_bounds.top().max(outer.top());
    let visible_bottom = row_bounds.bottom().min(outer.bottom());
    if visible_bottom <= visible_top
        || row_bounds.right() <= outer.left()
        || row_bounds.left() >= outer.right()
    {
        return Vec::new();
    }

    let mut strips = Vec::with_capacity(2);
    let left = outer.left();
    let right = outer.right();
    let row_left = row_bounds.left().clamp(left, right);
    let row_right = row_bounds.right().clamp(left, right);
    let height = visible_bottom - visible_top;

    if row_left > left {
        strips.push(Bounds::new(
            point(left, visible_top),
            size(row_left - left, height),
        ));
    }
    if row_right < right {
        strips.push(Bounds::new(
            point(row_right, visible_top),
            size(right - row_right, height),
        ));
    }
    strips
}

impl Element for SmoothScrollEditor {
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
        bounds: gpui_kit::Bounds<gpui_kit::Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        if let Some(editor_style) = &self.editor_style {
            let editor_style = editor_style(cx);
            self.editor
                .update(cx, |state, _| state.set_editor_style(editor_style));
        }
        self.child.prepaint(window, cx);
        self.smooth.borrow_mut().clear_pending_prepaint();
        if let Some(on_scrollability) = &self.on_scrollability {
            let editor = self.editor.read(cx);
            let input_bounds = editor.input_bounds();
            let content_height = editor.content_height_f64();
            let viewport_height = f64::from(f32::from(input_bounds.size.height));
            on_scrollability(
                can_scroll_vertically(content_height, viewport_height),
                window,
                cx,
            );
        }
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
        let editor = self.editor.clone();
        let smooth = self.smooth.clone();
        let hitbox_id = hitbox.id;
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !hitbox_id.should_handle_scroll(window) {
                return;
            }
            smooth_scroll_wheel(&editor, &smooth, event, true, window, cx);
        });

        if let Some(line_bands) = &self.line_bands {
            let editor = self.editor.read(cx);
            for (row, color) in line_bands(cx) {
                if let Some(row_bounds) = editor.row_bounds(row) {
                    for extension in band_side_strips(bounds, row_bounds) {
                        window.paint_quad(fill(extension, color));
                    }
                }
            }
        }

        self.child.paint(window, cx);
    }
}

pub(crate) fn smooth_scroll_wheel(
    editor: &Entity<EditorState>,
    smooth: &Rc<RefCell<SmoothScrollState>>,
    event: &ScrollEvent,
    check_input_bounds: bool,
    window: &mut Window,
    cx: &mut App,
) {
    if matches!(event.delta, ScrollDelta::Pixels(_)) || cx.reduce_motion() {
        smooth.borrow_mut().reset();
        return;
    }

    let (input_bounds, line_height, content_height, current_offset, current_y) = {
        let state = editor.read(cx);
        (
            state.input_bounds(),
            state.line_height().unwrap_or_else(|| window.line_height()),
            state.content_height_f64(),
            state.scroll_offset(),
            state.scroll_y_f64(),
        )
    };
    if check_input_bounds
        && input_bounds.size.width > px(0.)
        && input_bounds.size.height > px(0.)
        && !input_bounds.contains(&event.position)
    {
        return;
    }

    let delta = event.delta.pixel_delta(line_height);
    if delta.x == px(0.) && delta.y == px(0.) {
        return;
    }
    let viewport_height = f64::from(f32::from(input_bounds.size.height));
    let min_y = -(content_height - viewport_height).max(0.0);
    let overflows_v = can_scroll_vertically(content_height, viewport_height);
    if delta.y.abs() >= delta.x.abs() && !overflows_v {
        return;
    }

    let now = cx.background_executor().now();
    let current_x = f64::from(f32::from(current_offset.x));
    let dx = f64::from(f32::from(delta.x));
    let dy = f64::from(f32::from(delta.y));

    let (next_x, next_y, needs_next_frame) = {
        let mut state = smooth.borrow_mut();
        state.accumulate_wheel_delta(dx, dy, current_x, current_y, min_y, now)
    };

    editor.update(cx, |state, cx| {
        state.set_scroll_offset(point(px(next_x as f32), px(next_y as f32)), cx);
        state.set_scroll_y_f64(next_y, cx);
    });
    cx.stop_propagation();

    if needs_next_frame {
        ensure_next_frame(smooth.clone(), editor.downgrade(), window);
    }
}

pub(crate) fn smooth_scroll_editor_to_y(
    editor: &Entity<EditorState>,
    smooth: &Rc<RefCell<SmoothScrollState>>,
    target_y: f64,
    window: &mut Window,
    cx: &mut App,
) {
    let (current_offset, current_y, content_height, viewport_height) = {
        let state = editor.read(cx);
        (
            state.scroll_offset(),
            state.scroll_y_f64(),
            state.content_height_f64(),
            f64::from(f32::from(state.input_bounds().size.height)),
        )
    };
    let current_x = f64::from(f32::from(current_offset.x));
    let min_y = -(content_height - viewport_height).max(0.0);
    let target_y = target_y.clamp(min_y, 0.0);

    if cx.reduce_motion() {
        smooth.borrow_mut().reset();
        editor.update(cx, |state, cx| {
            let offset = state.scroll_offset();
            state.set_scroll_offset(point(offset.x, px(target_y as f32)), cx);
            state.set_scroll_y_f64(target_y, cx);
        });
        return;
    }

    let now = cx.background_executor().now();
    let (next_x, next_y, needs_next_frame) = smooth
        .borrow_mut()
        .animate_to_y(target_y, current_x, current_y, min_y, now);
    editor.update(cx, |state, cx| {
        state.set_scroll_offset(point(px(next_x as f32), px(next_y as f32)), cx);
        state.set_scroll_y_f64(next_y, cx);
    });
    if needs_next_frame {
        ensure_next_frame(smooth.clone(), editor.downgrade(), window);
    }
}

fn ensure_next_frame_scroll_handle(
    smooth: Rc<RefCell<SmoothScrollState>>,
    scroll_handle: ScrollHandle,
    view_id: EntityId,
    window: &Window,
) {
    {
        let mut state = smooth.borrow_mut();
        if !state.animating || state.scheduled_next_frame {
            return;
        }
        state.scheduled_next_frame = true;
    }

    let smooth_for_cb = smooth.clone();
    window.on_next_frame(move |window, cx| {
        {
            let mut state = smooth_for_cb.borrow_mut();
            state.scheduled_next_frame = false;
            if !state.animating {
                return;
            }
        }
        if cx.reduce_motion() {
            let (tx, ty) = {
                let mut state = smooth_for_cb.borrow_mut();
                let target = (state.target_x, state.target_y);
                state.reset();
                target
            };
            let max_offset = scroll_handle.max_offset();
            let min_x = -f64::from(f32::from(max_offset.x));
            let min_y = -f64::from(f32::from(max_offset.y));
            scroll_handle.set_offset(point(
                px(tx.clamp(min_x, 0.0) as f32),
                px(ty.clamp(min_y, 0.0) as f32),
            ));
            cx.notify(view_id);
            return;
        }

        let now = cx.background_executor().now();
        let (applied, keep_going) = smooth_for_cb
            .borrow_mut()
            .step_scroll_handle(&scroll_handle, now);
        if applied {
            cx.notify(view_id);
        }
        if keep_going {
            ensure_next_frame_scroll_handle(smooth_for_cb, scroll_handle, view_id, window);
        }
    });
}

pub(crate) struct SmoothScrollArea {
    id: ElementId,
    scroll_handle: ScrollHandle,
    smooth: Rc<RefCell<SmoothScrollState>>,
    child: AnyElement,
}

impl SmoothScrollArea {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        scroll_handle: &ScrollHandle,
        smooth: &Rc<RefCell<SmoothScrollState>>,
        child: impl IntoElement,
    ) -> Self {
        Self {
            id: id.into(),
            scroll_handle: scroll_handle.clone(),
            smooth: smooth.clone(),
            child: child.into_any_element(),
        }
    }
}

impl Element for SmoothScrollArea {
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
        bounds: gpui_kit::Bounds<gpui_kit::Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.child.prepaint(window, cx);
        self.smooth.borrow_mut().clear_pending_prepaint();
        hitbox
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: gpui_kit::Bounds<gpui_kit::Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let scroll_handle = self.scroll_handle.clone();
        let smooth = self.smooth.clone();
        let hitbox_id = hitbox.id;
        let view_id = window.current_view();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !hitbox_id.should_handle_scroll(window) {
                return;
            }
            if matches!(event.delta, ScrollDelta::Pixels(_)) || cx.reduce_motion() {
                smooth.borrow_mut().reset();
                return;
            }

            let bounds = scroll_handle.bounds();
            if bounds.size.width > px(0.)
                && bounds.size.height > px(0.)
                && !bounds.contains(&event.position)
            {
                return;
            }

            let delta = event.delta.pixel_delta(window.line_height());
            if delta.x == px(0.) && delta.y == px(0.) {
                return;
            }
            let max_offset = scroll_handle.max_offset();
            let min_x = -f64::from(f32::from(max_offset.x));
            let min_y = -f64::from(f32::from(max_offset.y));
            let overflows_h = max_offset.x > px(0.5);
            let overflows_v = max_offset.y > px(0.5);
            let dx = if overflows_h {
                f64::from(f32::from(delta.x))
            } else {
                0.0
            };
            let dy = if overflows_v {
                f64::from(f32::from(delta.y))
            } else {
                0.0
            };
            if dx == 0.0 && dy == 0.0 {
                return;
            }

            let now = cx.background_executor().now();
            let current_offset = scroll_handle.offset();
            let current_x = f64::from(f32::from(current_offset.x));
            let current_y = f64::from(f32::from(current_offset.y));

            let (next_x, next_y, needs_next_frame) = {
                let mut state = smooth.borrow_mut();
                state
                    .accumulate_wheel_delta_clamped(dx, dy, current_x, current_y, min_x, min_y, now)
            };

            scroll_handle.set_offset(point(px(next_x as f32), px(next_y as f32)));
            cx.notify(view_id);
            cx.stop_propagation();

            if needs_next_frame {
                ensure_next_frame_scroll_handle(
                    smooth.clone(),
                    scroll_handle.clone(),
                    view_id,
                    window,
                );
            }
        });

        self.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui_kit::{Bounds, point, px, size};

    use super::{SmoothScrollState, band_side_strips, can_scroll_vertically};

    #[test]
    fn vertical_scrollability_requires_real_content_overflow_and_a_viewport() {
        assert!(!can_scroll_vertically(100.0, 100.0));
        assert!(!can_scroll_vertically(100.5, 100.0));
        assert!(can_scroll_vertically(100.51, 100.0));
        assert!(!can_scroll_vertically(100.0, 0.0));
        assert!(!can_scroll_vertically(100.0, -1.0));
    }

    #[test]
    fn line_band_side_strips_fill_editor_edges_without_top_extension() {
        let outer = Bounds::new(point(px(10.), px(20.)), size(px(300.), px(200.)));
        let row = Bounds::new(point(px(40.), px(28.)), size(px(200.), px(18.)));

        let strips = band_side_strips(outer, row);
        assert_eq!(strips.len(), 2);
        assert!(strips.iter().any(|bounds| {
            bounds.left() == outer.left() && bounds.right() == px(40.) && bounds.top() == px(28.)
        }));
        assert!(strips.iter().any(|bounds| {
            bounds.left() == px(240.) && bounds.right() == outer.right() && bounds.top() == px(28.)
        }));
        assert!(strips.iter().all(|bounds| bounds.top() >= row.top()));
    }

    #[test]
    fn line_band_side_strips_skip_zero_width_and_out_of_bounds_rows() {
        let outer = Bounds::new(point(px(10.), px(20.)), size(px(300.), px(200.)));
        let zero_width = Bounds::new(point(px(10.), px(48.)), size(px(0.), px(18.)));
        let out_of_bounds = Bounds::new(point(px(40.), px(240.)), size(px(200.), px(18.)));

        assert!(band_side_strips(outer, zero_width).is_empty());
        assert!(band_side_strips(outer, out_of_bounds).is_empty());
    }

    #[test]
    fn wheel_delta_converges_smoothly_and_clamps_to_bounds() {
        let mut smooth = SmoothScrollState::default();
        let t0 = Instant::now();

        let (_, first_y, active) = smooth.accumulate_wheel_delta(0.0, -60.0, 0.0, 0.0, -200.0, t0);
        assert!(active);
        assert!(first_y < 0.0 && first_y > -60.0);

        let (_, second_y, active) = smooth.accumulate_wheel_delta(
            0.0,
            -60.0,
            0.0,
            first_y,
            -200.0,
            t0 + Duration::from_millis(16),
        );
        assert!(active);
        assert!(second_y < first_y && second_y > -120.0);

        // Scrolling past the bottom clamps the target to min_y.
        let (_, _, active) = smooth.accumulate_wheel_delta(
            0.0,
            -200.0,
            0.0,
            second_y,
            -200.0,
            t0 + Duration::from_millis(32),
        );
        assert!(active);
        assert_eq!(smooth.target_y, -200.0);
    }

    #[test]
    fn animate_to_y_eases_clamps_and_retargets_the_absolute_destination() {
        let mut smooth = SmoothScrollState::default();
        let t0 = Instant::now();

        let (_, first_y, active) = smooth.animate_to_y(-500.0, 0.0, 0.0, -200.0, t0);
        assert!(active);
        assert!(first_y < 0.0 && first_y > -200.0);
        assert_eq!(smooth.target_y, -200.0);

        let (_, second_y, active) =
            smooth.animate_to_y(50.0, 0.0, first_y, -200.0, t0 + Duration::from_millis(16));
        assert!(active);
        assert!(second_y > first_y && second_y < 0.0);
        assert_eq!(smooth.target_y, 0.0);
    }

    #[test]
    fn external_scroll_change_resets_when_not_pending_prepaint() {
        let mut smooth = SmoothScrollState::default();
        let t0 = Instant::now();

        let (_, first_y, active) = smooth.accumulate_wheel_delta(0.0, -60.0, 0.0, 0.0, -500.0, t0);
        assert!(active);
        smooth.clear_pending_prepaint();

        // Simulate user jumping via scrollbar or keyboard before another wheel event.
        let (_, jumped_y, active) = smooth.accumulate_wheel_delta(
            0.0,
            -60.0,
            0.0,
            -300.0,
            -500.0,
            t0 + Duration::from_millis(16),
        );
        assert!(active);
        assert!(jumped_y < -300.0 && jumped_y > -360.0);
        assert!(first_y > -60.0);
    }

    #[test]
    fn step_clamped_respects_horizontal_bounds_and_cancels_on_external_scroll() {
        let mut smooth = SmoothScrollState::default();
        let t0 = Instant::now();

        let (x0, y0, active) =
            smooth.accumulate_wheel_delta_clamped(-80.0, -80.0, 0.0, 0.0, -40.0, -100.0, t0);
        assert!(active);
        assert_eq!(smooth.target_x, -40.0);
        assert_eq!(smooth.target_y, -80.0);
        assert!((-40.0..0.0).contains(&x0));
        assert!(y0 < 0.0 && y0 > -80.0);

        smooth.clear_pending_prepaint();
        let (applied, keep_going) =
            smooth.step_clamped(-200.0, -90.0, -40.0, -100.0, t0 + Duration::from_millis(16));
        assert_eq!(applied, None);
        assert!(!keep_going);
        assert!(!smooth.is_animating());
    }
}
