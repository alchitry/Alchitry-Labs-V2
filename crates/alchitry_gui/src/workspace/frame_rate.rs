use std::{collections::VecDeque, time::Instant};

const WINDOW_NANOS: u128 = 500_000_000;

#[derive(Default)]
pub(crate) struct FrameRateTracker {
    frames: VecDeque<Instant>,
}

impl FrameRateTracker {
    pub(crate) fn record_frame(&mut self, now: Instant) {
        self.frames.push_back(now);
        self.discard_expired(now);
    }

    pub(crate) fn fps(&mut self, now: Instant) -> u32 {
        self.discard_expired(now);
        self.frames
            .iter()
            .filter(|frame| **frame <= now)
            .count()
            .saturating_mul(2)
            .min(u32::MAX as usize) as u32
    }

    fn discard_expired(&mut self, now: Instant) {
        while self
            .frames
            .front()
            .is_some_and(|frame| now.saturating_duration_since(*frame).as_nanos() >= WINDOW_NANOS)
        {
            self.frames.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn expires_frames_at_the_half_second_boundary() {
        let start = Instant::now();
        let mut tracker = FrameRateTracker::default();
        tracker.record_frame(start);
        tracker.record_frame(start + Duration::from_millis(250));

        assert_eq!(tracker.fps(start + Duration::from_millis(499)), 4);
        assert_eq!(tracker.fps(start + Duration::from_millis(500)), 2);
        assert_eq!(tracker.fps(start + Duration::from_millis(750)), 0);
    }

    #[test]
    fn reports_the_average_rate_over_the_window() {
        let start = Instant::now();
        let mut tracker = FrameRateTracker::default();
        for frame in 0..30 {
            tracker.record_frame(start + Duration::from_millis(frame * 16));
        }

        assert_eq!(tracker.fps(start + Duration::from_millis(464)), 60);
        assert_eq!(tracker.fps(start + Duration::from_millis(500)), 58);
    }
}
