use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, Window,
    profiler::{FRAME_BUDGET_FLOOR, FrameDurationSnapshot, UNKNOWN_REFRESH_FRAME_BUDGET},
};

const WINDOW: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameRateSample {
    pub(crate) fps: u32,
    pub(crate) dropped: bool,
}

impl FrameRateSample {
    pub(crate) fn label(self) -> String {
        format!("{} fps", self.fps)
    }
}

pub(crate) struct FrameRateMonitor {
    samples: VecDeque<(Instant, FrameDurationSnapshot)>,
    current: FrameRateSample,
}

impl FrameRateMonitor {
    pub(crate) fn new(window: &Window, cx: &App) -> Self {
        let now = Instant::now();
        let refresh_interval = window.refresh_interval(cx);
        let mut samples = VecDeque::with_capacity(4);
        samples.push_back((now, window.frame_duration_snapshot()));
        let current = effective_frame_rate(0, 0, 0, 0, 0, refresh_interval);
        Self { samples, current }
    }

    pub(crate) fn current(&self) -> FrameRateSample {
        self.current
    }

    pub(crate) fn sample(&mut self, window: &Window, cx: &App) -> FrameRateSample {
        self.sample_at(
            Instant::now(),
            window.frame_duration_snapshot(),
            window.refresh_interval(cx),
        )
    }

    fn sample_at(
        &mut self,
        now: Instant,
        snapshot: FrameDurationSnapshot,
        refresh_interval: Option<Duration>,
    ) -> FrameRateSample {
        self.samples.push_back((now, snapshot));
        while self.samples.len() >= 2
            && now.saturating_duration_since(self.samples[1].0) >= WINDOW
        {
            self.samples.pop_front();
        }

        let baseline = &self.samples.front().expect("just pushed").1;
        let current = &self.samples.back().expect("just pushed").1;
        self.current = sample_between(baseline, current, refresh_interval);
        self.current
    }
}

fn sample_between(
    baseline: &FrameDurationSnapshot,
    current: &FrameDurationSnapshot,
    refresh_interval: Option<Duration>,
) -> FrameRateSample {
    let mut measured_frames = 0u64;
    let mut late_frames = 0u64;
    let mut worst_work_ns = 0u64;

    for cur in &current.by_refresh_interval {
        let delta = baseline
            .by_refresh_interval
            .iter()
            .find(|prev| prev.refresh_interval == cur.refresh_interval)
            .map_or_else(|| cur.clone(), |prev| cur.since(prev));
        measured_frames += delta.frames_on_time + delta.frames_late;
        late_frames += delta.frames_late;
        if !delta.work.is_empty() {
            worst_work_ns = worst_work_ns.max(delta.work.max());
        }
    }

    let mut delta_draw = current.draw_duration_histogram.clone();
    let worst_draw_ns = if delta_draw
        .subtract(&baseline.draw_duration_histogram)
        .is_ok()
        && !delta_draw.is_empty()
    {
        delta_draw.max()
    } else {
        0
    };

    let mut delta_present = current.present_interval_histogram.clone();
    let worst_present_ns = if delta_present
        .subtract(&baseline.present_interval_histogram)
        .is_ok()
        && !delta_present.is_empty()
    {
        delta_present.max()
    } else {
        0
    };

    effective_frame_rate(
        worst_work_ns,
        worst_draw_ns,
        worst_present_ns,
        measured_frames,
        late_frames,
        refresh_interval,
    )
}

fn effective_frame_rate(
    worst_work_ns: u64,
    worst_draw_ns: u64,
    worst_present_ns: u64,
    measured_frames: u64,
    late_frames: u64,
    refresh_interval: Option<Duration>,
) -> FrameRateSample {
    let refresh_interval = refresh_interval.unwrap_or(UNKNOWN_REFRESH_FRAME_BUDGET);
    let budget = refresh_interval.max(FRAME_BUDGET_FLOOR);
    let max_fps = 1.0 / refresh_interval.as_secs_f64();

    let worst_frame_ns = worst_work_ns.max(worst_draw_ns);
    let worst_period_ns = worst_frame_ns.max(worst_present_ns);
    let dropped = if measured_frames > 0 {
        late_frames > 0
    } else {
        Duration::from_nanos(worst_draw_ns) > budget
    };
    let fps = if worst_period_ns == 0 {
        max_fps
    } else {
        (1e9 / worst_period_ns as f64).min(max_fps)
    };

    FrameRateSample {
        fps: fps.round() as u32,
        dropped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_window_reports_display_refresh_rate_without_drops() {
        let sixty = effective_frame_rate(0, 0, 0, 0, 0, None);
        assert_eq!(sixty, FrameRateSample { fps: 60, dropped: false });
        assert_eq!(sixty.label(), "60 fps");

        let high_refresh =
            effective_frame_rate(0, 0, 0, 0, 0, Some(Duration::from_nanos(8_333_333)));
        assert_eq!(
            high_refresh,
            FrameRateSample {
                fps: 120,
                dropped: false,
            }
        );
    }

    #[test]
    fn fast_renders_clamp_to_refresh_rate() {
        let sample = effective_frame_rate(
            2_000_000,
            1_500_000,
            0,
            5,
            0,
            Some(Duration::from_nanos(16_666_667)),
        );
        assert_eq!(sample, FrameRateSample { fps: 60, dropped: false });
    }

    #[test]
    fn slow_frame_work_lowers_fps_and_flags_dropped() {
        let sample = effective_frame_rate(
            40_000_000,
            35_000_000,
            0,
            3,
            1,
            Some(Duration::from_nanos(16_666_667)),
        );
        assert_eq!(sample, FrameRateSample { fps: 25, dropped: true });
    }

    #[test]
    fn animation_present_interval_caps_delivered_fps() {
        let sample = effective_frame_rate(
            4_000_000,
            3_000_000,
            33_333_333,
            5,
            0,
            Some(Duration::from_nanos(16_666_667)),
        );
        assert_eq!(sample, FrameRateSample { fps: 30, dropped: false });
    }

    #[test]
    fn unmeasured_slow_draw_still_flags_dropped() {
        let sample = effective_frame_rate(0, 50_000_000, 0, 0, 0, None);
        assert_eq!(sample, FrameRateSample { fps: 20, dropped: true });
    }
}
