//! Animated vertical drag-and-drop list reordering primitives for GPUI.
//!
//! Ported from Alchitry Labs V2's `DragAndDropZone` / `Draggable` / `DropZone`:
//! - Grabbing a row smoothly collapses its original slot while displaying a
//!   translucent floating copy anchored to the pointer's grab offset.
//! - Hovering over any drop target smoothly expands a placeholder gap showing
//!   where the row will land.
//! - Releasing smoothly animates the translucent copy into place while
//!   solidifying it (`0.6 -> 1.0`) before committing the reorder.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    hash::Hash,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::*;

pub(crate) const DRAG_ALPHA: f32 = 0.6;
pub(crate) const DROP_MARGIN_PX: f32 = 20.0;
pub(crate) const COLLAPSE_DURATION: Duration = Duration::from_millis(200);
pub(crate) const DROP_ZONE_DURATION: Duration = Duration::from_millis(200);
pub(crate) const SETTLE_DURATION: Duration = Duration::from_millis(200);

/// Simple ease-out cubic tween driven by GPUI's executor clock (`Instant`) so
/// animations are deterministic in both live runs and GPUI UI tests.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SmoothTween {
    from: f32,
    to: f32,
    started_at: Instant,
    duration: Duration,
}

impl SmoothTween {
    pub(crate) fn constant(value: f32, now: Instant) -> Self {
        Self {
            from: value,
            to: value,
            started_at: now,
            duration: Duration::ZERO,
        }
    }

    pub(crate) fn new(from: f32, to: f32, now: Instant, duration: Duration) -> Self {
        Self {
            from,
            to,
            started_at: now,
            duration,
        }
    }

    pub(crate) fn retarget(&mut self, new_target: f32, now: Instant, duration: Duration) {
        if (self.to - new_target).abs() < 1e-4 {
            return;
        }
        self.from = self.value(now);
        self.to = new_target;
        self.started_at = now;
        self.duration = duration;
    }

    pub(crate) fn value(&self, now: Instant) -> f32 {
        if self.duration.is_zero() || (self.from - self.to).abs() < 1e-5 {
            return self.to;
        }
        let elapsed = now.saturating_duration_since(self.started_at).as_secs_f32();
        let t = (elapsed / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        self.from + (self.to - self.from) * eased
    }

    pub(crate) fn is_animating(&self, now: Instant) -> bool {
        (self.from - self.to).abs() > 1e-4
            && !self.duration.is_zero()
            && now.saturating_duration_since(self.started_at) < self.duration
    }
}

#[derive(Clone, Debug)]
pub(crate) enum ReorderPhase {
    Dragging {
        /// Overlay top Y relative to the list viewport's top edge.
        current_y: f32,
        /// Vertical offset from the grabbed row's top edge to the pointer (`KeepOffset`).
        grab_offset_y: f32,
        /// True once the pointer has moved after grabbing.
        pointer_moved: bool,
    },
    Settling {
        release_y: f32,
        fallback_target_y: f32,
        progress_tween: SmoothTween,
        alpha_tween: SmoothTween,
        commit_slot: Option<usize>,
    },
}

/// Complete state of an in-progress vertical reorder drag or settle animation.
#[derive(Clone, Debug)]
pub(crate) struct ActiveReorderDrag<K: Copy + Eq + Hash> {
    pub(crate) key: K,
    pub(crate) dragged_height: f32,
    pub(crate) dragged_width: f32,
    pub(crate) orig_collapse: SmoothTween,
    /// One height tween per drop slot in `0..=remaining_count`.
    pub(crate) slot_heights: Vec<SmoothTween>,
    /// One highlight alpha tween per drop slot in `0..=remaining_count`.
    pub(crate) slot_alphas: Vec<SmoothTween>,
    /// Currently hovered drop slot in `0..=remaining_count`, if any.
    pub(crate) active_slot: Option<usize>,
    pub(crate) phase: ReorderPhase,
}

impl<K: Copy + Eq + Hash> ActiveReorderDrag<K> {
    pub(crate) fn start(
        key: K,
        remaining_count: usize,
        row_bounds: Bounds<Pixels>,
        viewport_bounds: Bounds<Pixels>,
        pointer_y: Pixels,
        now: Instant,
    ) -> Self {
        let dragged_height = f32::from(row_bounds.size.height).max(1.0);
        let dragged_width = f32::from(row_bounds.size.width).max(1.0);
        let current_y = f32::from(row_bounds.origin.y - viewport_bounds.origin.y);
        let grab_offset_y = f32::from(pointer_y - row_bounds.origin.y);
        let slot_count = remaining_count + 1;
        Self {
            key,
            dragged_height,
            dragged_width,
            orig_collapse: SmoothTween::new(1.0, 0.0, now, COLLAPSE_DURATION),
            slot_heights: vec![SmoothTween::constant(0.0, now); slot_count],
            slot_alphas: vec![SmoothTween::constant(0.0, now); slot_count],
            active_slot: None,
            phase: ReorderPhase::Dragging {
                current_y,
                grab_offset_y,
                pointer_moved: false,
            },
        }
    }

    pub(crate) fn update_pointer(
        &mut self,
        pointer_y: Pixels,
        viewport_bounds: Bounds<Pixels>,
        slot_bounds: &[Option<Bounds<Pixels>>],
        now: Instant,
    ) {
        let ReorderPhase::Dragging {
            current_y,
            grab_offset_y,
            pointer_moved,
        } = &mut self.phase
        else {
            return;
        };
        let new_y = f32::from(pointer_y - viewport_bounds.origin.y) - *grab_offset_y;
        if (new_y - *current_y).abs() > 0.5 {
            *pointer_moved = true;
        }
        *current_y = new_y;

        if !*pointer_moved {
            return;
        }

        let new_slot = pick_drop_slot(f32::from(pointer_y), slot_bounds, self.active_slot);
        if new_slot != self.active_slot {
            self.set_active_slot(new_slot, now);
        }
    }

    pub(crate) fn set_active_slot(&mut self, slot: Option<usize>, now: Instant) {
        self.active_slot = slot;
        for (idx, (h_tween, a_tween)) in self
            .slot_heights
            .iter_mut()
            .zip(self.slot_alphas.iter_mut())
            .enumerate()
        {
            if Some(idx) == slot {
                h_tween.retarget(1.0, now, DROP_ZONE_DURATION);
                a_tween.retarget(1.0, now, DROP_ZONE_DURATION);
            } else {
                h_tween.retarget(0.0, now, DROP_ZONE_DURATION);
                a_tween.retarget(0.0, now, DROP_ZONE_DURATION);
            }
        }
    }

    pub(crate) fn begin_settle(
        &mut self,
        viewport_bounds: Bounds<Pixels>,
        slot_bounds: &[Option<Bounds<Pixels>>],
        orig_row_bounds: Option<Bounds<Pixels>>,
        cancel: bool,
        now: Instant,
    ) {
        let release_y = match self.phase {
            ReorderPhase::Dragging { current_y, .. } => current_y,
            ReorderPhase::Settling { .. } => return,
        };

        let commit_slot = if cancel { None } else { self.active_slot };
        let target_y = if let Some(slot) = commit_slot {
            // Keep the active slot expanded at full height while fading out its tint
            // so the floating row settles directly into the exact placeholder space.
            for (idx, (h_tween, a_tween)) in self
                .slot_heights
                .iter_mut()
                .zip(self.slot_alphas.iter_mut())
                .enumerate()
            {
                a_tween.retarget(0.0, now, SETTLE_DURATION);
                if idx == slot {
                    h_tween.retarget(1.0, now, SETTLE_DURATION);
                } else {
                    h_tween.retarget(0.0, now, SETTLE_DURATION);
                }
            }
            slot_bounds
                .get(slot)
                .and_then(|bounds| *bounds)
                .map(|bounds| f32::from(bounds.origin.y - viewport_bounds.origin.y))
                .unwrap_or(release_y)
        } else {
            // No drop slot (or cancelled): shrink any open drop slots and grow the
            // original row slot back open as the floating copy animates home.
            self.active_slot = None;
            for (h_tween, a_tween) in self
                .slot_heights
                .iter_mut()
                .zip(self.slot_alphas.iter_mut())
            {
                h_tween.retarget(0.0, now, SETTLE_DURATION);
                a_tween.retarget(0.0, now, SETTLE_DURATION);
            }
            self.orig_collapse.retarget(1.0, now, SETTLE_DURATION);
            orig_row_bounds
                .map(|bounds| f32::from(bounds.origin.y - viewport_bounds.origin.y))
                .unwrap_or(release_y)
        };

        self.phase = ReorderPhase::Settling {
            release_y,
            fallback_target_y: target_y,
            progress_tween: SmoothTween::new(0.0, 1.0, now, SETTLE_DURATION),
            alpha_tween: SmoothTween::new(DRAG_ALPHA, 1.0, now, SETTLE_DURATION),
            commit_slot,
        };
    }

    pub(crate) fn overlay_y(
        &self,
        viewport_bounds: Bounds<Pixels>,
        slot_bounds: &[Option<Bounds<Pixels>>],
        orig_row_bounds: Option<Bounds<Pixels>>,
        now: Instant,
    ) -> f32 {
        match &self.phase {
            ReorderPhase::Dragging { current_y, .. } => *current_y,
            ReorderPhase::Settling {
                release_y,
                fallback_target_y,
                progress_tween,
                commit_slot,
                ..
            } => {
                let live_target_y = match commit_slot {
                    Some(slot) => slot_bounds
                        .get(*slot)
                        .and_then(|bounds| *bounds)
                        .map(|bounds| f32::from(bounds.origin.y - viewport_bounds.origin.y))
                        .unwrap_or(*fallback_target_y),
                    None => orig_row_bounds
                        .map(|bounds| f32::from(bounds.origin.y - viewport_bounds.origin.y))
                        .unwrap_or(*fallback_target_y),
                };
                let t = progress_tween.value(now);
                release_y + (live_target_y - release_y) * t
            }
        }
    }

    pub(crate) fn overlay_alpha(&self, now: Instant) -> f32 {
        match &self.phase {
            ReorderPhase::Dragging { .. } => DRAG_ALPHA,
            ReorderPhase::Settling { alpha_tween, .. } => alpha_tween.value(now),
        }
    }

    pub(crate) fn is_dragging(&self) -> bool {
        matches!(self.phase, ReorderPhase::Dragging { .. })
    }

    pub(crate) fn is_animating(&self, now: Instant) -> bool {
        if self.orig_collapse.is_animating(now)
            || self.slot_heights.iter().any(|t| t.is_animating(now))
            || self.slot_alphas.iter().any(|t| t.is_animating(now))
        {
            return true;
        }
        match &self.phase {
            ReorderPhase::Dragging { .. } => false,
            ReorderPhase::Settling {
                progress_tween,
                alpha_tween,
                ..
            } => progress_tween.is_animating(now) || alpha_tween.is_animating(now),
        }
    }

    /// Returns `Some(commit_slot)` once the settle animation has finished.
    pub(crate) fn finished_settle(&self, now: Instant) -> Option<Option<usize>> {
        let ReorderPhase::Settling {
            progress_tween,
            alpha_tween,
            commit_slot,
            ..
        } = &self.phase
        else {
            return None;
        };
        if !progress_tween.is_animating(now) && !alpha_tween.is_animating(now) {
            Some(*commit_slot)
        } else {
            None
        }
    }
}

/// Picks which drop slot contains `pointer_y` (within `DROP_MARGIN_PX` of its
/// painted bounds), preferring `current_slot` if it still contains `pointer_y`
/// to avoid boundary flicker.
pub(crate) fn pick_drop_slot(
    pointer_y: f32,
    slot_bounds: &[Option<Bounds<Pixels>>],
    current_slot: Option<usize>,
) -> Option<usize> {
    let contains = |bounds: Bounds<Pixels>| {
        let top = f32::from(bounds.origin.y) - DROP_MARGIN_PX;
        let bottom = f32::from(bounds.origin.y + bounds.size.height) + DROP_MARGIN_PX;
        pointer_y >= top && pointer_y <= bottom
    };
    if let Some(active) = current_slot
        && let Some(Some(bounds)) = slot_bounds.get(active)
        && contains(*bounds)
    {
        return Some(active);
    }
    let mut best: Option<(usize, f32)> = None;
    for (idx, maybe_bounds) in slot_bounds.iter().enumerate() {
        let Some(bounds) = maybe_bounds else {
            continue;
        };
        if contains(*bounds) {
            let center = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
            let dist = (pointer_y - center).abs();
            if best.is_none_or(|(_, best_dist)| dist < best_dist) {
                best = Some((idx, dist));
            }
        }
    }
    best.map(|(idx, _)| idx)
}

/// Shared measured bounds updated during prepaint for the viewport, rows, and drop slots.
pub(crate) struct ReorderBoundsRegistry<K: Copy + Eq + Hash> {
    pub(crate) viewport: Rc<Cell<Bounds<Pixels>>>,
    pub(crate) rows: Rc<RefCell<HashMap<K, Bounds<Pixels>>>>,
    pub(crate) slots: Rc<RefCell<Vec<Option<Bounds<Pixels>>>>>,
}

impl<K: Copy + Eq + Hash> Default for ReorderBoundsRegistry<K> {
    fn default() -> Self {
        Self {
            viewport: Rc::new(Cell::new(Bounds::default())),
            rows: Rc::new(RefCell::new(HashMap::new())),
            slots: Rc::new(RefCell::new(Vec::new())),
        }
    }
}

impl<K: Copy + Eq + Hash> ReorderBoundsRegistry<K> {
    pub(crate) fn clear_slots(&self) {
        self.slots.borrow_mut().clear();
    }
}

/// Zero-size overlay element that records its parent's bounds during prepaint
/// without affecting layout or hit-testing.
pub(crate) struct BoundsObserver {
    on_bounds: Rc<dyn Fn(Bounds<Pixels>)>,
}

impl BoundsObserver {
    pub(crate) fn new(on_bounds: impl Fn(Bounds<Pixels>) + 'static) -> Self {
        Self {
            on_bounds: Rc::new(on_bounds),
        }
    }
}

impl Element for BoundsObserver {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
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
        let style = Style {
            position: Position::Absolute,
            inset: Edges::all(px(0.0).into()),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        (self.on_bounds)(bounds);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

type DragMoveHandler = Rc<dyn Fn(Pixels, &mut Window, &mut App)>;
type DragUpHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Invisible window-level mouse listener active while a vertical reorder drag
/// is in flight so fast pointer movement and release anywhere in the window
/// are always delivered reliably.
pub(crate) struct DragSessionListener {
    on_move: DragMoveHandler,
    on_up: DragUpHandler,
}

impl DragSessionListener {
    pub(crate) fn new(
        on_move: impl Fn(Pixels, &mut Window, &mut App) + 'static,
        on_up: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            on_move: Rc::new(on_move),
            on_up: Rc::new(on_up),
        }
    }
}

impl Element for DragSessionListener {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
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
        (window.request_layout(Style::default(), [], cx), ())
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
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        _: &mut App,
    ) {
        let on_move = self.on_move.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                on_move(event.position.y, window, cx);
            }
        });
        let on_up = self.on_up.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                on_up(window, cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui_kit::{Bounds, point, px, size};

    use super::{SmoothTween, pick_drop_slot};

    #[test]
    fn smooth_tween_interpolates_and_retargets_smoothly() {
        let t0 = Instant::now();
        let mut tween = SmoothTween::new(0.0, 1.0, t0, Duration::from_millis(200));
        assert!((tween.value(t0) - 0.0).abs() < 1e-4);
        assert!(tween.is_animating(t0 + Duration::from_millis(50)));
        let mid = tween.value(t0 + Duration::from_millis(100));
        assert!(
            mid > 0.5 && mid < 1.0,
            "expected ease-out midpoint, got {mid}"
        );
        assert!((tween.value(t0 + Duration::from_millis(200)) - 1.0).abs() < 1e-4);
        assert!(!tween.is_animating(t0 + Duration::from_millis(200)));

        // Mid-flight retarget preserves current value as new start
        let t_mid = t0 + Duration::from_millis(100);
        tween.retarget(0.0, t_mid, Duration::from_millis(200));
        assert!((tween.value(t_mid) - mid).abs() < 1e-4);
        assert!((tween.value(t_mid + Duration::from_millis(200)) - 0.0).abs() < 1e-4);
    }

    #[test]
    fn pick_drop_slot_prefers_active_slot_and_selects_nearest_within_margin() {
        let slots = vec![
            Some(Bounds::new(point(px(0.), px(0.)), size(px(400.), px(1.)))),
            Some(Bounds::new(point(px(0.), px(70.)), size(px(400.), px(64.)))),
            Some(Bounds::new(point(px(0.), px(200.)), size(px(400.), px(1.)))),
        ];

        // Hovering near top divider picks slot 0
        assert_eq!(pick_drop_slot(10.0, &slots, None), Some(0));
        // Hovering in the dead zone between slot 0 (0..20) and slot 1 (50..154) returns None
        assert_eq!(pick_drop_slot(35.0, &slots, None), None);
        // Hovering inside expanded slot 1 keeps slot 1 active
        assert_eq!(pick_drop_slot(100.0, &slots, Some(1)), Some(1));
        // Hovering near bottom divider picks slot 2
        assert_eq!(pick_drop_slot(210.0, &slots, Some(1)), Some(2));
    }
}
