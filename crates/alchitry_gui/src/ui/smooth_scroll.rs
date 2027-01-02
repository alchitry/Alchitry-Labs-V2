use std::{cell::RefCell, rc::Rc, time::Instant};

use gpui_kit::{
    AnyElement, App, Bounds, DispatchPhase, Div, Element, ElementId, Entity, GlobalElementId,
    Hitbox, HitboxBehavior, InteractiveElement, IntoElement, LayoutId, ParentElement, Pixels,
    Point, ScrollDelta, ScrollEvent, ScrollHandle, ScrollStrategy, Stateful,
    StatefulInteractiveElement, Styled, UniformList, UniformListScrollHandle, WeakEntity, Window,
    component::{input::EditorState, scroll::ScrollableElement},
    div, point, px,
};

const SMOOTH_SCROLL_TAU_SECS: f64 = 0.048;
const INITIAL_STEP_SECS: f64 = 1.0 / 60.0;
const MAX_FRAME_DT_SECS: f64 = 0.05;
const SETTLE_EPSILON_PX: f64 = 0.25;
const EXTERNAL_SCROLL_EPSILON_PX: f64 = 0.75;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Step {
    pub(crate) offset: Point<f64>,
    pub(crate) animating: bool,
    pub(crate) moved: bool,
}

#[derive(Clone, Copy, Debug)]
struct FrameStep {
    applied: Option<Point<f64>>,
    keep_going: bool,
}

#[derive(Default)]
pub(crate) struct SmoothScrollState {
    animating: bool,
    scheduled_next_frame: bool,
    pending_prepaint: bool,
    last_step_at: Option<Instant>,
    current: Point<f64>,
    target: Point<f64>,
    last_applied: Point<f64>,
}

impl SmoothScrollState {
    pub(crate) fn is_animating(&self) -> bool {
        self.animating
    }

    pub(crate) fn last_applied_offset(&self) -> Point<f64> {
        self.last_applied
    }

    pub(crate) fn reset(&mut self) {
        self.animating = false;
        self.pending_prepaint = false;
        self.last_step_at = None;
    }

    fn stop(&mut self) {
        self.reset();
    }

    pub(crate) fn clear_pending_prepaint(&mut self) {
        self.pending_prepaint = false;
    }

    fn has_remaining_distance(&self) -> bool {
        (self.target.x - self.current.x).abs() >= SETTLE_EPSILON_PX
            || (self.target.y - self.current.y).abs() >= SETTLE_EPSILON_PX
    }

    fn clamp(offset: Point<f64>, min_offset: Point<f64>) -> Point<f64> {
        point(
            offset.x.clamp(min_offset.x, 0.0),
            offset.y.clamp(min_offset.y, 0.0),
        )
    }

    fn sync_with_actual(&mut self, actual: Point<f64>) {
        if !self.animating {
            self.current = actual;
            self.target = actual;
        } else if !self.pending_prepaint {
            if (actual.x - self.last_applied.x).abs() > EXTERNAL_SCROLL_EPSILON_PX {
                self.current.x = actual.x;
                self.target.x = actual.x;
            }
            if (actual.y - self.last_applied.y).abs() > EXTERNAL_SCROLL_EPSILON_PX {
                self.current.y = actual.y;
                self.target.y = actual.y;
            }
        }
    }

    fn record_applied(&mut self, offset: Point<f64>) {
        // Native offsets are quantized to f32 pixels; the external-scroll epsilon absorbs that.
        self.last_applied = offset;
        self.pending_prepaint = true;
    }

    pub(crate) fn scroll_by(
        &mut self,
        delta: Point<f64>,
        actual: Point<f64>,
        min_offset: Point<f64>,
        now: Instant,
    ) -> Step {
        self.sync_with_actual(actual);
        let previous_target = self.target;
        self.target = Self::clamp(
            point(self.target.x + delta.x, self.target.y + delta.y),
            min_offset,
        );
        self.current = Self::clamp(self.current, min_offset);
        let moved = self.target != previous_target;

        let dt = if !self.animating {
            INITIAL_STEP_SECS
        } else {
            self.last_step_at
                .map(|last| now.saturating_duration_since(last).as_secs_f64())
                .unwrap_or(0.0)
                .clamp(0.0, MAX_FRAME_DT_SECS)
        };
        self.last_step_at = Some(now);
        self.advance_by(dt);
        self.current = Self::clamp(self.current, min_offset);
        self.animating = self.has_remaining_distance();
        if !self.animating {
            self.current = self.target;
            self.last_step_at = None;
        }
        self.record_applied(self.current);
        Step {
            offset: self.current,
            animating: self.animating,
            moved,
        }
    }

    pub(crate) fn scroll_to_y(
        &mut self,
        target_y: f64,
        actual: Point<f64>,
        min_offset: Point<f64>,
        now: Instant,
    ) -> Step {
        self.sync_with_actual(actual);
        let target_y = target_y.clamp(min_offset.y, 0.0);
        self.scroll_by(
            point(0.0, target_y - self.target.y),
            actual,
            min_offset,
            now,
        )
    }

    fn jump_by(&mut self, delta: Point<f64>, actual: Point<f64>, min_offset: Point<f64>) -> Step {
        self.stop();
        self.sync_with_actual(actual);
        let previous_target = self.target;
        self.target = Self::clamp(
            point(self.target.x + delta.x, self.target.y + delta.y),
            min_offset,
        );
        self.current = self.target;
        self.animating = false;
        self.last_step_at = None;
        self.record_applied(self.current);
        Step {
            offset: self.current,
            animating: false,
            moved: self.target != previous_target,
        }
    }

    fn jump_to_y(&mut self, target_y: f64, actual: Point<f64>, min_offset: Point<f64>) -> Step {
        self.stop();
        self.sync_with_actual(actual);
        let target = Self::clamp(point(self.target.x, target_y), min_offset);
        let moved = target != self.target;
        self.target = target;
        self.current = target;
        self.last_step_at = None;
        self.record_applied(target);
        Step {
            offset: target,
            animating: false,
            moved,
        }
    }

    fn advance_by(&mut self, dt: f64) {
        let alpha = 1.0 - (-dt / SMOOTH_SCROLL_TAU_SECS).exp();
        self.current.x += (self.target.x - self.current.x) * alpha;
        self.current.y += (self.target.y - self.current.y) * alpha;
        if (self.target.x - self.current.x).abs() < SETTLE_EPSILON_PX {
            self.current.x = self.target.x;
        }
        if (self.target.y - self.current.y).abs() < SETTLE_EPSILON_PX {
            self.current.y = self.target.y;
        }
    }

    fn step(&mut self, actual: Point<f64>, min_offset: Point<f64>, now: Instant) -> FrameStep {
        if !self.animating {
            return FrameStep {
                applied: None,
                keep_going: false,
            };
        }
        self.sync_with_actual(actual);
        self.target = Self::clamp(self.target, min_offset);
        self.current = Self::clamp(self.current, min_offset);
        if !self.has_remaining_distance() {
            self.reset();
            return FrameStep {
                applied: None,
                keep_going: false,
            };
        }

        let dt = self
            .last_step_at
            .map(|last| now.saturating_duration_since(last).as_secs_f64())
            .unwrap_or(INITIAL_STEP_SECS)
            .clamp(0.0, MAX_FRAME_DT_SECS);
        self.last_step_at = Some(now);
        if dt <= 0.0 {
            return FrameStep {
                applied: None,
                keep_going: true,
            };
        }
        self.advance_by(dt);
        self.current = Self::clamp(self.current, min_offset);
        let keep_going = self.has_remaining_distance();
        if !keep_going {
            self.current = self.target;
            self.animating = false;
            self.last_step_at = None;
        }
        self.record_applied(self.current);
        FrameStep {
            applied: Some(self.current),
            keep_going,
        }
    }
}

#[derive(Clone)]
pub(crate) struct SmoothScrollHandle {
    handle: ScrollHandle,
    state: Rc<RefCell<SmoothScrollState>>,
}

impl Default for SmoothScrollHandle {
    fn default() -> Self {
        Self {
            handle: ScrollHandle::new(),
            state: Rc::new(RefCell::new(SmoothScrollState::default())),
        }
    }
}

impl SmoothScrollHandle {
    pub(crate) fn scroll_handle(&self) -> &ScrollHandle {
        &self.handle
    }

    pub(crate) fn is_animating(&self) -> bool {
        self.state.borrow().is_animating()
    }

    pub(crate) fn stop(&self) {
        self.state.borrow_mut().stop();
    }

    pub(crate) fn reset_to_origin(&self) {
        self.stop();
        self.handle.set_offset(point(px(0.), px(0.)));
    }
}

#[derive(Clone)]
pub(crate) struct SmoothUniformListScrollHandle {
    handle: UniformListScrollHandle,
    state: Rc<RefCell<SmoothScrollState>>,
}

impl Default for SmoothUniformListScrollHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl SmoothUniformListScrollHandle {
    pub(crate) fn new() -> Self {
        Self {
            handle: UniformListScrollHandle::new(),
            state: Rc::new(RefCell::new(SmoothScrollState::default())),
        }
    }

    pub(crate) fn scroll_handle(&self) -> &UniformListScrollHandle {
        &self.handle
    }

    pub(crate) fn scroll_to_item(&self, ix: usize, strategy: ScrollStrategy) {
        self.state.borrow_mut().stop();
        self.handle.scroll_to_item(ix, strategy);
    }
}

#[derive(Clone)]
pub(crate) struct SmoothEditorScroll {
    editor: Entity<EditorState>,
    state: Rc<RefCell<SmoothScrollState>>,
}

impl SmoothEditorScroll {
    pub(crate) fn new(editor: &Entity<EditorState>) -> Self {
        Self {
            editor: editor.clone(),
            state: Rc::new(RefCell::new(SmoothScrollState::default())),
        }
    }

    pub(crate) fn editor(&self) -> &Entity<EditorState> {
        &self.editor
    }

    pub(crate) fn stop(&self) {
        self.state.borrow_mut().stop();
    }

    pub(crate) fn is_animating(&self) -> bool {
        self.state.borrow().is_animating()
    }

    pub(crate) fn effective_offset(&self, actual: Point<f64>) -> Point<f64> {
        let state = self.state.borrow();
        if self.is_animating() {
            state.last_applied_offset()
        } else {
            actual
        }
    }

    pub(crate) fn clear_pending_prepaint(&self) {
        self.state.borrow_mut().clear_pending_prepaint();
    }

    pub(crate) fn handle_wheel(
        &self,
        event: &ScrollEvent,
        check_viewport: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        handle_wheel(
            EditorTarget(self.editor.downgrade()),
            &self.state,
            event,
            check_viewport,
            false,
            window,
            cx,
        );
    }

    pub(crate) fn scroll_to_y(&self, target_y: f64, window: &mut Window, cx: &mut App) {
        scroll_to_y(
            EditorTarget(self.editor.downgrade()),
            &self.state,
            target_y,
            window,
            cx,
        );
    }
}

#[derive(Clone, Copy)]
struct ScrollMetrics {
    offset: Point<f64>,
    min_offset: Point<f64>,
    overflow: Point<bool>,
    viewport: Bounds<Pixels>,
    line_height: Pixels,
}

trait ScrollTarget: Clone + 'static {
    fn metrics(&self, window: &Window, cx: &App) -> Option<ScrollMetrics>;
    fn apply(&self, offset: Point<f64>, cx: &mut App);
}

#[derive(Clone)]
struct EditorTarget(WeakEntity<EditorState>);

impl ScrollTarget for EditorTarget {
    fn metrics(&self, window: &Window, cx: &App) -> Option<ScrollMetrics> {
        let editor = self.0.upgrade()?;
        let state = editor.read(cx);
        let viewport = state.input_bounds();
        let viewport_height = to_f64(viewport.size.height);
        let content_height = state.content_height_f64();
        let scroll = state.scroll_offset();
        let min_y = -(content_height - viewport_height).max(0.0);
        Some(ScrollMetrics {
            offset: point(to_f64(scroll.x), state.scroll_y_f64()),
            min_offset: point(f64::NEG_INFINITY, min_y),
            overflow: point(true, can_scroll_vertically(content_height, viewport_height)),
            viewport,
            line_height: state.line_height().unwrap_or_else(|| window.line_height()),
        })
    }

    fn apply(&self, offset: Point<f64>, cx: &mut App) {
        if let Some(editor) = self.0.upgrade() {
            editor.update(cx, |state, cx| {
                let target_x = px(offset.x as f32);
                if state.scroll_offset().x != target_x {
                    state.set_scroll_offset(point(target_x, px(offset.y as f32)), cx);
                }
                state.set_scroll_y_f64(offset.y, cx);
            });
        }
    }
}

#[derive(Clone)]
struct HandleTarget {
    handle: ScrollHandle,
    view_id: gpui_kit::EntityId,
}

impl ScrollTarget for HandleTarget {
    fn metrics(&self, window: &Window, _: &App) -> Option<ScrollMetrics> {
        let offset = self.handle.offset();
        let max_offset = self.handle.max_offset();
        let viewport = self.handle.bounds();
        Some(ScrollMetrics {
            offset: to_f64_point(offset),
            min_offset: point(-to_f64(max_offset.x), -to_f64(max_offset.y)),
            overflow: point(max_offset.x > px(0.5), max_offset.y > px(0.5)),
            viewport,
            line_height: window.line_height(),
        })
    }

    fn apply(&self, offset: Point<f64>, cx: &mut App) {
        self.handle.set_offset(to_px_point(offset));
        cx.notify(self.view_id);
    }
}

fn ensure_next_frame<T: ScrollTarget>(
    target: T,
    smooth: Rc<RefCell<SmoothScrollState>>,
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
        let Some(metrics) = target.metrics(window, cx) else {
            smooth_for_cb.borrow_mut().stop();
            return;
        };
        if cx.reduce_motion() {
            let target_offset = {
                let mut state = smooth_for_cb.borrow_mut();
                let target = SmoothScrollState::clamp(state.target, metrics.min_offset);
                state.stop();
                target
            };
            target.apply(target_offset, cx);
            return;
        }

        let now = cx.background_executor().now();
        let step = smooth_for_cb
            .borrow_mut()
            .step(metrics.offset, metrics.min_offset, now);
        if let Some(offset) = step.applied {
            target.apply(offset, cx);
        }
        if step.keep_going {
            ensure_next_frame(target, smooth_for_cb, window);
        }
    });
}

fn handle_wheel<T: ScrollTarget>(
    target: T,
    smooth: &Rc<RefCell<SmoothScrollState>>,
    event: &ScrollEvent,
    check_viewport: bool,
    map_vertical_to_horizontal: bool,
    window: &mut Window,
    cx: &mut App,
) {
    // Trackpad pixel deltas intentionally retain native scrolling and momentum.
    if matches!(event.delta, ScrollDelta::Pixels(_)) {
        smooth.borrow_mut().stop();
        return;
    }

    let Some(metrics) = target.metrics(window, cx) else {
        smooth.borrow_mut().stop();
        return;
    };
    if check_viewport
        && metrics.viewport.size.width > px(0.)
        && metrics.viewport.size.height > px(0.)
        && !metrics.viewport.contains(&event.position)
    {
        return;
    }

    let raw_delta = event.delta.pixel_delta(metrics.line_height);
    let (delta, overflow) = mapped_delta(
        point(to_f64(raw_delta.x), to_f64(raw_delta.y)),
        metrics.overflow,
        map_vertical_to_horizontal,
    );
    let delta = point(
        if overflow.x { delta.x } else { 0.0 },
        if overflow.y { delta.y } else { 0.0 },
    );
    if delta.x == 0.0 && delta.y == 0.0 {
        return;
    }

    let reduced_motion = cx.reduce_motion();
    let now = cx.background_executor().now();
    let step = if reduced_motion {
        smooth
            .borrow_mut()
            .jump_by(delta, metrics.offset, metrics.min_offset)
    } else {
        smooth
            .borrow_mut()
            .scroll_by(delta, metrics.offset, metrics.min_offset, now)
    };
    if !step.moved {
        return;
    }
    target.apply(step.offset, cx);
    cx.stop_propagation();
    if step.animating {
        ensure_next_frame(target, smooth.clone(), window);
    }
}

fn mapped_delta(
    mut delta: Point<f64>,
    overflow: Point<bool>,
    map_vertical_to_horizontal: bool,
) -> (Point<f64>, Point<bool>) {
    let mut overflow = overflow;
    if map_vertical_to_horizontal && delta.y.abs() >= delta.x.abs() && overflow.x {
        delta.x = delta.y;
        delta.y = 0.0;
        overflow.y = false;
    }
    (delta, overflow)
}

fn scroll_to_y<T: ScrollTarget>(
    target: T,
    smooth: &Rc<RefCell<SmoothScrollState>>,
    target_y: f64,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(metrics) = target.metrics(window, cx) else {
        smooth.borrow_mut().stop();
        return;
    };
    let step = if cx.reduce_motion() {
        smooth
            .borrow_mut()
            .jump_to_y(target_y, metrics.offset, metrics.min_offset)
    } else {
        smooth.borrow_mut().scroll_to_y(
            target_y,
            metrics.offset,
            metrics.min_offset,
            cx.background_executor().now(),
        )
    };
    target.apply(step.offset, cx);
    if step.animating {
        ensure_next_frame(target, smooth.clone(), window);
    }
}

/// Builds a clipped, relative container with an axis-locked smooth vertical
/// scroll area and an overlaid vertical scrollbar.
pub(crate) fn smooth_vertical_scroll_region(
    region_id: impl Into<ElementId>,
    scroll_id: impl Into<ElementId>,
    handle: &SmoothScrollHandle,
    content: impl IntoElement,
) -> Stateful<Div> {
    div()
        .id(region_id)
        .relative()
        .overflow_hidden()
        .child(
            div()
                .id(scroll_id)
                .size_full()
                .overflow_y_scroll()
                .restrict_scroll_to_axis()
                .child(content)
                .smooth_scroll(handle),
        )
        .vertical_scrollbar(handle.scroll_handle())
}

/// A tracked scrollable div gets its handle and wheel animation attached together.
/// Keep this wrapper inside any `occlude()` container so its hitbox can receive scroll events.
pub(crate) trait SmoothScrollExt {
    fn smooth_scroll(self, handle: &SmoothScrollHandle) -> SmoothScrollArea;
}

impl SmoothScrollExt for Stateful<Div> {
    fn smooth_scroll(self, handle: &SmoothScrollHandle) -> SmoothScrollArea {
        SmoothScrollArea {
            handle: handle.handle.clone(),
            smooth: handle.state.clone(),
            map_vertical_wheel_to_horizontal: false,
            on_wheel: None,
            child: self.track_scroll(&handle.handle).into_any_element(),
        }
    }
}

impl SmoothScrollExt for gpui_kit::component::VirtualList {
    fn smooth_scroll(self, handle: &SmoothScrollHandle) -> SmoothScrollArea {
        SmoothScrollArea {
            handle: handle.handle.clone(),
            smooth: handle.state.clone(),
            map_vertical_wheel_to_horizontal: false,
            on_wheel: None,
            child: self.into_any_element(),
        }
    }
}

pub(crate) trait SmoothUniformListExt {
    fn smooth_scroll_uniform_list(self, handle: &SmoothUniformListScrollHandle)
    -> SmoothScrollArea;
}

impl SmoothUniformListExt for UniformList {
    fn smooth_scroll_uniform_list(
        self,
        handle: &SmoothUniformListScrollHandle,
    ) -> SmoothScrollArea {
        let base_handle = handle.handle.0.borrow().base_handle.clone();
        SmoothScrollArea {
            handle: base_handle,
            smooth: handle.state.clone(),
            map_vertical_wheel_to_horizontal: false,
            on_wheel: None,
            child: self.track_scroll(&handle.handle).into_any_element(),
        }
    }
}

pub(crate) struct SmoothScrollArea {
    handle: ScrollHandle,
    smooth: Rc<RefCell<SmoothScrollState>>,
    map_vertical_wheel_to_horizontal: bool,
    on_wheel: Option<WheelObserver>,
    child: AnyElement,
}

impl SmoothScrollArea {
    pub(crate) fn map_vertical_wheel_to_horizontal(mut self) -> Self {
        self.map_vertical_wheel_to_horizontal = true;
        self
    }

    pub(crate) fn on_wheel(
        mut self,
        callback: impl Fn(&ScrollEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_wheel = Some(Rc::new(callback));
        self
    }
}

impl Element for SmoothScrollArea {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui_kit::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui_kit::InspectorElementId>,
        bounds: Bounds<Pixels>,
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
        _: Option<&gpui_kit::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let target = HandleTarget {
            handle: self.handle.clone(),
            view_id: window.current_view(),
        };
        let smooth = self.smooth.clone();
        let map_vertical = self.map_vertical_wheel_to_horizontal;
        let on_wheel = self.on_wheel.clone();
        let hitbox_id = hitbox.id;
        // Paint child first so nested SmoothScrollAreas register their capture
        // listeners ahead of outer scroll areas and get first crack at wheel
        // events (falling through to the outer scroll area when at an edge or
        // when the inner region has no overflow).
        self.child.paint(window, cx);
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture && hitbox_id.should_handle_scroll(window) {
                if let Some(callback) = &on_wheel {
                    callback(event, window, cx);
                }
                handle_wheel(
                    target.clone(),
                    &smooth,
                    event,
                    true,
                    map_vertical,
                    window,
                    cx,
                );
            }
        });
    }
}

type WheelObserver = Rc<dyn Fn(&ScrollEvent, &mut Window, &mut App)>;

pub(crate) struct SmoothScrollEditor {
    id: ElementId,
    smooth: SmoothEditorScroll,
    child: AnyElement,
    on_wheel: Option<WheelObserver>,
}

impl SmoothScrollEditor {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        smooth: &SmoothEditorScroll,
        child: impl IntoElement,
    ) -> Self {
        Self {
            id: id.into(),
            smooth: smooth.clone(),
            child: child.into_any_element(),
            on_wheel: None,
        }
    }

    pub(crate) fn on_wheel(
        mut self,
        callback: impl Fn(&ScrollEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_wheel = Some(Rc::new(callback));
        self
    }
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
        _: Option<&gpui_kit::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui_kit::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.child.prepaint(window, cx);
        self.smooth.clear_pending_prepaint();
        hitbox
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui_kit::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let smooth = self.smooth.clone();
        let on_wheel = self.on_wheel.clone();
        let hitbox_id = hitbox.id;
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture && hitbox_id.should_handle_scroll(window) {
                if let Some(observer) = &on_wheel {
                    observer(event, window, cx);
                }
                smooth.handle_wheel(event, true, window, cx);
            }
        });
        self.child.paint(window, cx);
    }
}

pub(crate) fn can_scroll_vertically(content_height: f64, viewport_height: f64) -> bool {
    viewport_height > 0.0 && content_height > viewport_height + 0.5
}

fn to_f64(value: Pixels) -> f64 {
    f64::from(f32::from(value))
}

fn to_f64_point(offset: Point<Pixels>) -> Point<f64> {
    point(to_f64(offset.x), to_f64(offset.y))
}

fn to_px_point(offset: Point<f64>) -> Point<Pixels> {
    point(px(offset.x as f32), px(offset.y as f32))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui_kit::point;

    use super::{SmoothScrollState, can_scroll_vertically, mapped_delta};

    #[test]
    fn vertical_scrollability_requires_real_content_overflow_and_a_viewport() {
        assert!(!can_scroll_vertically(100.0, 100.0));
        assert!(!can_scroll_vertically(100.5, 100.0));
        assert!(can_scroll_vertically(100.51, 100.0));
        assert!(!can_scroll_vertically(100.0, 0.0));
        assert!(!can_scroll_vertically(100.0, -1.0));
    }

    #[test]
    fn wheel_delta_converges_smoothly_and_clamps_to_bounds() {
        let mut smooth = SmoothScrollState::default();
        let t0 = Instant::now();

        let first = smooth.scroll_by(point(0.0, -60.0), point(0.0, 0.0), point(0.0, -200.0), t0);
        assert!(first.animating);
        assert!(first.offset.y < 0.0 && first.offset.y > -60.0);

        let second = smooth.scroll_by(
            point(0.0, -60.0),
            first.offset,
            point(0.0, -200.0),
            t0 + Duration::from_millis(16),
        );
        assert!(second.animating);
        assert!(second.offset.y < first.offset.y && second.offset.y > -120.0);

        smooth.scroll_by(
            point(0.0, -200.0),
            second.offset,
            point(0.0, -200.0),
            t0 + Duration::from_millis(32),
        );
        assert_eq!(smooth.target.y, -200.0);
    }

    #[test]
    fn scroll_to_y_eases_clamps_and_retargets_the_absolute_destination() {
        let mut smooth = SmoothScrollState::default();
        let t0 = Instant::now();

        let first = smooth.scroll_to_y(-500.0, point(0.0, 0.0), point(0.0, -200.0), t0);
        assert!(first.animating);
        assert!(first.offset.y < 0.0 && first.offset.y > -200.0);
        assert_eq!(smooth.target.y, -200.0);

        let second = smooth.scroll_to_y(
            50.0,
            first.offset,
            point(0.0, -200.0),
            t0 + Duration::from_millis(16),
        );
        assert!(second.animating);
        assert!(second.offset.y > first.offset.y && second.offset.y < 0.0);
        assert_eq!(smooth.target.y, 0.0);
    }

    #[test]
    fn external_scroll_change_resets_when_not_pending_prepaint() {
        let mut smooth = SmoothScrollState::default();
        let t0 = Instant::now();

        let first = smooth.scroll_by(point(0.0, -60.0), point(0.0, 0.0), point(0.0, -500.0), t0);
        assert!(first.animating);
        smooth.clear_pending_prepaint();

        let jumped = smooth.scroll_by(
            point(0.0, -60.0),
            point(0.0, -300.0),
            point(0.0, -500.0),
            t0 + Duration::from_millis(16),
        );
        assert!(jumped.animating);
        assert!(jumped.offset.y < -300.0 && jumped.offset.y > -360.0);
        assert!(first.offset.y > -60.0);
    }

    #[test]
    fn mapping_vertical_wheel_to_horizontal_passes_events_at_the_edge() {
        let (delta, overflow) = mapped_delta(point(0.0, -60.0), point(true, false), true);
        assert_eq!(delta, point(-60.0, 0.0));
        assert_eq!(overflow, point(true, false));

        let mut smooth = SmoothScrollState::default();
        let moved = smooth.scroll_by(
            point(delta.x, 0.0),
            point(0.0, 0.0),
            point(-100.0, 0.0),
            Instant::now(),
        );
        assert!(moved.moved);
        let mut at_edge_scroll = SmoothScrollState::default();
        let at_edge = at_edge_scroll.scroll_by(
            point(-60.0, 0.0),
            point(-100.0, 0.0),
            point(-100.0, 0.0),
            Instant::now(),
        );
        assert!(!at_edge.moved);
    }
}
