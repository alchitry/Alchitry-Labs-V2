use std::{
    collections::VecDeque,
    fs::OpenOptions,
    io::{self, Write},
    time::{Duration, Instant},
};

use gpui_kit::{
    App, Window,
    profiler::{FRAME_BUDGET_FLOOR, FrameDurationSnapshot, UNKNOWN_REFRESH_FRAME_BUDGET},
};

const WINDOW: Duration = Duration::from_millis(500);
const PERF_LOG_ENV: &str = "ALCHITRY_PERF_LOG";
const PERF_LOG_HEADER: &str = "elapsed_s,refresh_ms,fps,frames_on_time,frames_late,draw_count,draw_avg_ms,draw_p95_ms,draw_p99_ms,draw_max_ms,dirty_to_present_p95_ms,dirty_to_present_p99_ms,present_interval_p95_ms,present_interval_p99_ms,present_interval_max_ms";

enum PerfLogSink {
    Stderr,
    File(std::fs::File),
}

impl PerfLogSink {
    fn write_line(&mut self, line: &str) {
        let _ = match self {
            Self::Stderr => writeln!(io::stderr(), "{line}"),
            Self::File(file) => writeln!(file, "{line}").and_then(|()| file.flush()),
        };
    }
}

struct PerfLogWriter {
    started_at: Instant,
    last_logged_at: Instant,
    sink: PerfLogSink,
}

impl PerfLogWriter {
    fn from_env(now: Instant) -> Option<Self> {
        let target = std::env::var(PERF_LOG_ENV).ok()?;
        let trimmed = target.trim();
        if trimmed.is_empty() || trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
            return None;
        }
        let mut sink = if trimmed.eq_ignore_ascii_case("stderr") || trimmed == "1" {
            PerfLogSink::Stderr
        } else {
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(trimmed)
                .ok()?;
            PerfLogSink::File(file)
        };
        sink.write_line(PERF_LOG_HEADER);
        Some(Self {
            started_at: now,
            last_logged_at: now,
            sink,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn maybe_log(
        &mut self,
        now: Instant,
        baseline: &FrameDurationSnapshot,
        current: &FrameDurationSnapshot,
        sample: FrameRateSample,
        on_time: u64,
        late: u64,
        draw_stats: (u64, f64, f64, f64, f64),
        refresh_interval: Option<Duration>,
    ) {
        if now.saturating_duration_since(self.last_logged_at) < WINDOW {
            return;
        }
        self.last_logged_at = now;

        let (draw_count, draw_avg, draw_p95, draw_p99, draw_max) = draw_stats;
        if draw_count == 0 && on_time == 0 && late == 0 {
            return;
        }

        let (dirty_p95, dirty_p99) = if current.dirty_to_present_histogram.len()
            > baseline.dirty_to_present_histogram.len()
        {
            let mut delta_dirty = current.dirty_to_present_histogram.clone();
            if delta_dirty
                .subtract(&baseline.dirty_to_present_histogram)
                .is_ok()
                && !delta_dirty.is_empty()
            {
                (
                    delta_dirty.value_at_quantile(0.95) as f64 / 1e6,
                    delta_dirty.value_at_quantile(0.99) as f64 / 1e6,
                )
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };

        let (present_p95, present_p99, present_max) = if current.present_interval_histogram.len()
            > baseline.present_interval_histogram.len()
        {
            let mut delta_present = current.present_interval_histogram.clone();
            if delta_present
                .subtract(&baseline.present_interval_histogram)
                .is_ok()
                && !delta_present.is_empty()
            {
                (
                    delta_present.value_at_quantile(0.95) as f64 / 1e6,
                    delta_present.value_at_quantile(0.99) as f64 / 1e6,
                    delta_present.max() as f64 / 1e6,
                )
            } else {
                (0.0, 0.0, 0.0)
            }
        } else {
            (0.0, 0.0, 0.0)
        };

        let elapsed_s = now.saturating_duration_since(self.started_at).as_secs_f64();
        let refresh_ms = refresh_interval
            .unwrap_or(UNKNOWN_REFRESH_FRAME_BUDGET)
            .as_secs_f64()
            * 1000.0;

        self.sink.write_line(&format!(
            "{elapsed_s:.2},{refresh_ms:.2},{},{on_time},{late},{draw_count},{draw_avg:.3},{draw_p95:.3},{draw_p99:.3},{draw_max:.3},{dirty_p95:.3},{dirty_p99:.3},{present_p95:.3},{present_p99:.3},{present_max:.3}",
            sample.fps
        ));
    }
}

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
    perf_log: Option<PerfLogWriter>,
}

impl FrameRateMonitor {
    pub(crate) fn new(window: &Window, cx: &App) -> Self {
        let now = Instant::now();
        let refresh_interval = window.refresh_interval(cx);
        let mut samples = VecDeque::with_capacity(4);
        samples.push_back((now, window.frame_duration_snapshot()));
        let current = effective_frame_rate(0.0, 0.0, 0, 0, refresh_interval);
        let perf_log = PerfLogWriter::from_env(now);
        Self {
            samples,
            current,
            perf_log,
        }
    }

    pub(crate) fn perf_log_enabled(&self) -> bool {
        self.perf_log.is_some()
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
        while self.samples.len() >= 2 && now.saturating_duration_since(self.samples[1].0) >= WINDOW
        {
            self.samples.pop_front();
        }

        let baseline = &self.samples.front().expect("just pushed").1;
        let current = &self.samples.back().expect("just pushed").1;
        let want_draw_quantiles = self
            .perf_log
            .as_ref()
            .is_some_and(|log| now.saturating_duration_since(log.last_logged_at) >= WINDOW);
        let (sample, on_time, late, draw_stats) =
            sample_between(baseline, current, refresh_interval, want_draw_quantiles);
        self.current = sample;
        if let Some(perf_log) = self.perf_log.as_mut() {
            perf_log.maybe_log(
                now,
                baseline,
                current,
                self.current,
                on_time,
                late,
                draw_stats,
                refresh_interval,
            );
        }
        self.current
    }
}

fn sample_between(
    baseline: &FrameDurationSnapshot,
    current: &FrameDurationSnapshot,
    refresh_interval: Option<Duration>,
    want_draw_quantiles: bool,
) -> (FrameRateSample, u64, u64, (u64, f64, f64, f64, f64)) {
    let mut on_time_frames = 0u64;
    let mut late_frames = 0u64;
    let mut total_work_ns = 0.0;
    let mut work_samples = 0u64;

    for cur in &current.by_refresh_interval {
        let prev = baseline
            .by_refresh_interval
            .iter()
            .find(|prev| prev.refresh_interval == cur.refresh_interval);
        if let Some(prev) = prev
            && cur.frames_on_time == prev.frames_on_time
            && cur.frames_late == prev.frames_late
            && cur.work.len() == prev.work.len()
        {
            // O(1) idle fast path: avoid cloning & subtracting the 20k-bucket work histogram.
            continue;
        }
        let delta = prev.map_or_else(|| cur.clone(), |prev| cur.since(prev));
        on_time_frames += delta.frames_on_time;
        late_frames += delta.frames_late;
        if !delta.work.is_empty() {
            let count = delta.work.len();
            total_work_ns += delta.work.mean() * count as f64;
            work_samples += count;
        }
    }

    let measured_frames = on_time_frames + late_frames;
    let avg_work_ns = if work_samples > 0 {
        total_work_ns / work_samples as f64
    } else {
        0.0
    };

    let (avg_draw_ns, draw_stats) =
        if current.draw_duration_histogram.len() > baseline.draw_duration_histogram.len() {
            let mut delta_draw = current.draw_duration_histogram.clone();
            if delta_draw
                .subtract(&baseline.draw_duration_histogram)
                .is_ok()
                && !delta_draw.is_empty()
            {
                let mean_ns = delta_draw.mean();
                let stats = if want_draw_quantiles {
                    (
                        delta_draw.len(),
                        mean_ns / 1e6,
                        delta_draw.value_at_quantile(0.95) as f64 / 1e6,
                        delta_draw.value_at_quantile(0.99) as f64 / 1e6,
                        delta_draw.max() as f64 / 1e6,
                    )
                } else {
                    (delta_draw.len(), mean_ns / 1e6, 0.0, 0.0, 0.0)
                };
                (mean_ns, stats)
            } else {
                (0.0, (0, 0.0, 0.0, 0.0, 0.0))
            }
        } else {
            (0.0, (0, 0.0, 0.0, 0.0, 0.0))
        };

    let sample = effective_frame_rate(
        avg_work_ns,
        avg_draw_ns,
        measured_frames,
        late_frames,
        refresh_interval,
    );
    (sample, on_time_frames, late_frames, draw_stats)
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
