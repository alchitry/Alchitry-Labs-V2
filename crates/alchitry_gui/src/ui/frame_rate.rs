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
    pub(crate) avg_frame_ms_tenths: u32,
    pub(crate) budget_ms_tenths: u32,
}

impl FrameRateSample {
    pub(crate) fn label(self) -> String {
        format!("{} fps", self.fps)
    }

    pub(crate) fn tooltip(self) -> String {
        let budget = f64::from(self.budget_ms_tenths) / 10.0;
        if self.avg_frame_ms_tenths == 0 {
            format!("Idle · budget {budget:.1} ms")
        } else {
            let work = f64::from(self.avg_frame_ms_tenths) / 10.0;
            format!("Avg frame work (0.5s): {work:.1} ms · budget {budget:.1} ms")
        }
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
        let current = effective_frame_rate(0.0, 0.0, 0, 0, refresh_interval);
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
    let mut total_work_ns = 0.0;
    let mut work_samples = 0u64;

    for cur in &current.by_refresh_interval {
        let delta = baseline
            .by_refresh_interval
            .iter()
            .find(|prev| prev.refresh_interval == cur.refresh_interval)
            .map_or_else(|| cur.clone(), |prev| cur.since(prev));
        measured_frames += delta.frames_on_time + delta.frames_late;
        late_frames += delta.frames_late;
        if !delta.work.is_empty() {
            let count = delta.work.len();
            total_work_ns += delta.work.mean() * count as f64;
            work_samples += count;
        }
    }

    let avg_work_ns = if work_samples > 0 {
        total_work_ns / work_samples as f64
    } else {
        0.0
    };

    let mut delta_draw = current.draw_duration_histogram.clone();
    let avg_draw_ns = if delta_draw
        .subtract(&baseline.draw_duration_histogram)
        .is_ok()
        && !delta_draw.is_empty()
    {
        delta_draw.mean()
    } else {
        0.0
    };

    effective_frame_rate(
        avg_work_ns,
        avg_draw_ns,
        measured_frames,
        late_frames,
        refresh_interval,
    )
}

fn effective_frame_rate(
    avg_work_ns: f64,
    avg_draw_ns: f64,
    measured_frames: u64,
    late_frames: u64,
    refresh_interval: Option<Duration>,
) -> FrameRateSample {
    let refresh_interval = refresh_interval.unwrap_or(UNKNOWN_REFRESH_FRAME_BUDGET);
    let budget = refresh_interval.max(FRAME_BUDGET_FLOOR);
    let max_fps = 1.0 / refresh_interval.as_secs_f64();

    let avg_frame_ns = avg_work_ns.max(avg_draw_ns);
    let dropped = if measured_frames > 0 {
        late_frames > 0
    } else {
        avg_frame_ns > budget.as_nanos() as f64
    };
    let fps = if avg_frame_ns <= 0.0 {
        max_fps
    } else {
        (1e9 / avg_frame_ns).min(max_fps)
    };

    FrameRateSample {
        fps: fps.round() as u32,
        dropped,
        avg_frame_ms_tenths: (avg_frame_ns / 100_000.0).round() as u32,
        budget_ms_tenths: (refresh_interval.as_nanos() as f64 / 100_000.0).round() as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_window_reports_display_refresh_rate_without_drops() {
        let sixty = effective_frame_rate(0.0, 0.0, 0, 0, None);
        assert_eq!(sixty.fps, 60);
        assert!(!sixty.dropped);
        assert_eq!(sixty.label(), "60 fps");
        assert_eq!(sixty.tooltip(), "Idle · budget 16.7 ms");

        let high_refresh =
            effective_frame_rate(0.0, 0.0, 0, 0, Some(Duration::from_nanos(6_944_444)));
        assert_eq!(high_refresh.fps, 144);
        assert!(!high_refresh.dropped);
        assert_eq!(high_refresh.label(), "144 fps");
    }

    #[test]
    fn fast_renders_clamp_to_refresh_rate() {
        let sample = effective_frame_rate(
            2_000_000.0,
            1_500_000.0,
            5,
            0,
            Some(Duration::from_nanos(6_944_444)),
        );
        assert_eq!(sample.fps, 144);
        assert!(!sample.dropped);
        assert_eq!(
            sample.tooltip(),
            "Avg frame work (0.5s): 2.0 ms · budget 6.9 ms"
        );
    }

    #[test]
    fn slow_average_frame_work_lowers_fps_and_flags_dropped() {
        let sample = effective_frame_rate(
            40_000_000.0,
            35_000_000.0,
            3,
            1,
            Some(Duration::from_nanos(16_666_667)),
        );
        assert_eq!(sample.fps, 25);
        assert!(sample.dropped);
    }

    #[test]
    fn unmeasured_slow_draw_still_flags_dropped() {
        let sample = effective_frame_rate(0.0, 50_000_000.0, 0, 0, None);
        assert_eq!(sample.fps, 20);
        assert!(sample.dropped);
    }
}
