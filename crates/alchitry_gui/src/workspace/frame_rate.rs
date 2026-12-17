use std::{
    cell::RefCell,
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, Bounds, Display, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId,
    Pixels, Style, Window,
};

const WINDOW_NANOS: u128 = 500_000_000;

/// The frame rate the interface targets. A frame that took longer than one
/// budget (1 / MAX_FPS) to render counts as dropped.
const MAX_FPS: u32 = 60;

/// The longest a single render may take before its frame is considered dropped.
const FRAME_BUDGET: Duration = Duration::from_nanos(1_000_000_000 / MAX_FPS as u64);

#[derive(Default)]
pub(crate) struct FrameRateTracker {
    /// The render durations recorded in the window, paired with the time
    /// each render finished.
    renders: VecDeque<(Instant, Duration)>,
}

impl FrameRateTracker {
    /// Records that a render taking `duration` finished at `now`.
    pub(crate) fn record_render(&mut self, now: Instant, duration: Duration) {
        self.renders.push_back((now, duration));
        self.discard_expired(now);
    }

    /// The longest render time over the last half second: the largest time
    /// elapsed during a single render among the renders recorded in the
    /// window. Returns [`Duration::ZERO`] when no render falls inside it.
    pub(crate) fn longest_render_time(&mut self, now: Instant) -> Duration {
        self.discard_expired(now);
        self.renders
            .iter()
            .map(|(_, duration)| *duration)
            .max()
            .unwrap_or(Duration::ZERO)
    }

    /// Whether any render in the window took longer than the frame budget,
    /// meaning at least one frame was dropped.
    pub(crate) fn dropped_frame(&mut self, now: Instant) -> bool {
        self.longest_render_time(now) > FRAME_BUDGET
    }

    fn discard_expired(&mut self, now: Instant) {
        while self.renders.front().is_some_and(|(recorded, _)| {
            now.saturating_duration_since(*recorded).as_nanos() >= WINDOW_NANOS
        }) {
            self.renders.pop_front();
        }
    }
}

/// An invisible element that records how long the current render took. It is
/// placed last in the view tree so its paint runs at the end of the frame's
/// draw pass; measuring from the start of [`Render::render`] until this
/// element paints captures the time elapsed during a single render (building
/// the element tree, laying it out, and painting it) rather than the time
/// between frames.
pub(crate) struct RenderTimeRecorder {
    tracker: Rc<RefCell<FrameRateTracker>>,
    render_start: Instant,
}

impl RenderTimeRecorder {
    pub(crate) fn new(tracker: Rc<RefCell<FrameRateTracker>>, render_start: Instant) -> Self {
        Self {
            tracker,
            render_start,
        }
    }
}

impl Element for RenderTimeRecorder {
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
        (
            window.request_layout(
                Style {
                    display: Display::None,
                    ..Default::default()
                },
                None,
                cx,
            ),
            (),
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) {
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
        let now = Instant::now();
        self.tracker
            .borrow_mut()
            .record_render(now, now.saturating_duration_since(self.render_start));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn reports_the_longest_render_time_in_the_window() {
        let start = Instant::now();
        let mut tracker = FrameRateTracker::default();
        tracker.record_render(start, Duration::from_millis(5));
        tracker.record_render(
            start + Duration::from_millis(10),
            Duration::from_millis(120),
        );
        tracker.record_render(start + Duration::from_millis(20), Duration::from_millis(8));

        assert_eq!(
            tracker.longest_render_time(start + Duration::from_millis(30)),
            Duration::from_millis(120)
        );
    }

    #[test]
    fn has_no_render_time_until_a_render_lands_in_the_window() {
        let start = Instant::now();
        let mut tracker = FrameRateTracker::default();

        assert_eq!(tracker.longest_render_time(start), Duration::ZERO);
        assert!(!tracker.dropped_frame(start));
    }

    #[test]
    fn expires_renders_at_the_half_second_boundary() {
        let start = Instant::now();
        let mut tracker = FrameRateTracker::default();
        tracker.record_render(start, Duration::from_millis(100));
        tracker.record_render(
            start + Duration::from_millis(250),
            Duration::from_millis(300),
        );

        assert_eq!(
            tracker.longest_render_time(start + Duration::from_millis(499)),
            Duration::from_millis(300)
        );
        // Only the render recorded at 250 ms is still inside the window.
        assert_eq!(
            tracker.longest_render_time(start + Duration::from_millis(700)),
            Duration::from_millis(300)
        );
        assert_eq!(
            tracker.longest_render_time(start + Duration::from_millis(750)),
            Duration::ZERO
        );
    }

    #[test]
    fn a_slow_render_after_an_idle_period_still_flags_a_drop() {
        let start = Instant::now();
        let mut tracker = FrameRateTracker::default();
        tracker.record_render(start, Duration::from_millis(10));
        assert!(!tracker.dropped_frame(start + Duration::from_millis(11)));

        tracker.record_render(
            start + Duration::from_secs(5),
            FRAME_BUDGET + Duration::from_millis(1),
        );
        assert!(tracker.dropped_frame(start + Duration::from_secs(5) + Duration::from_millis(1)));
    }

    #[test]
    fn flags_a_render_that_exceeds_the_budget_as_dropped() {
        let start = Instant::now();
        let mut tracker = FrameRateTracker::default();
        tracker.record_render(start, FRAME_BUDGET);
        assert!(!tracker.dropped_frame(start + Duration::from_millis(1)));

        tracker.record_render(start, FRAME_BUDGET + Duration::from_nanos(1));
        assert!(tracker.dropped_frame(start + Duration::from_millis(1)));

        // Once the over-budget render leaves the window, the drop clears.
        assert!(!tracker.dropped_frame(start + Duration::from_millis(500)));
    }
}
