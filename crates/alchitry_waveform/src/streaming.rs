use std::sync::Arc;

use crate::{
    block::TransitionBlock,
    loader::group_is_empty,
    signal::{
        HardwareSignalSpec, LoadedWaveform, OverflowGap, SignalRole, WaveGroup, WaveSignal,
        extract_hardware_signal_value,
    },
    summary::TRANSITION_BLOCK_SIZE,
    transitions::WaveTransitions,
    value::{SignalValueKind, Transition},
};

#[derive(Clone, Debug)]
struct StreamingSignalTrack {
    spec: HardwareSignalSpec,
    id: String,
    frozen_blocks: std::collections::VecDeque<Arc<TransitionBlock>>,
    tail: Vec<Transition>,
    evicted_any: bool,
    cached_transitions: Option<WaveTransitions>,
}

impl StreamingSignalTrack {
    fn new(spec: HardwareSignalSpec) -> Self {
        let id = format!("hw_{}_{}", spec.lsb, spec.full_path);
        Self {
            spec,
            id,
            frozen_blocks: std::collections::VecDeque::new(),
            tail: Vec::new(),
            evicted_any: false,
            cached_transitions: None,
        }
    }

    #[inline]
    fn first_time_ps(&self) -> Option<u64> {
        self.frozen_blocks
            .front()
            .map(|b| b.summary.start_time_ps)
            .or_else(|| self.tail.first().map(|t| t.time_ps))
    }

    fn push_value(&mut self, time_ps: u64, value: SignalValueKind, max_transitions: usize) {
        if let Some(last) = self.tail.last_mut() {
            if last.time_ps == time_ps {
                if last.value == value {
                    return;
                }
                last.value = value;
                let prev_same = if self.tail.len() >= 2 {
                    self.tail[self.tail.len() - 2].value == self.tail[self.tail.len() - 1].value
                } else {
                    self.frozen_blocks
                        .back()
                        .is_some_and(|b| b.last_value_eq(&self.tail[0].value))
                };
                if prev_same {
                    self.tail.pop();
                }
                self.cached_transitions = None;
                return;
            }
            if last.value == value {
                return;
            }
        } else if self
            .frozen_blocks
            .back()
            .is_some_and(|b| b.last_value_eq(&value))
        {
            return;
        }

        self.tail.push(Transition { time_ps, value });
        self.cached_transitions = None;

        if self.tail.len() >= TRANSITION_BLOCK_SIZE {
            let chunk = std::mem::replace(&mut self.tail, Vec::with_capacity(64));
            if let Some(block) = TransitionBlock::from_vec(chunk) {
                self.frozen_blocks.push_back(Arc::new(block));
            }
            let max_blocks = max_transitions.div_ceil(TRANSITION_BLOCK_SIZE).max(1);
            while self.frozen_blocks.len() > max_blocks {
                self.frozen_blocks.pop_front();
                self.evicted_any = true;
            }
        }
    }

    fn snapshot_transitions(
        &mut self,
        origin_cycle: u64,
        period_ps: u64,
        pending_tail: &[(u64, &[u32])],
    ) -> WaveTransitions {
        if pending_tail.is_empty() {
            if let Some(ref cached) = self.cached_transitions {
                return cached.clone();
            }
            let mut blocks =
                Vec::with_capacity(self.frozen_blocks.len() + usize::from(!self.tail.is_empty()));
            blocks.extend(self.frozen_blocks.iter().cloned());
            if let Some(tail_block) = TransitionBlock::from_vec(self.tail.clone()) {
                blocks.push(Arc::new(tail_block));
            }
            let built = WaveTransitions::from_blocks(blocks);
            self.cached_transitions = Some(built.clone());
            return built;
        }

        // Overlay transient partial-page samples onto a clone of the small tail block
        // without mutating committed streaming state.
        let mut combined_tail = self.tail.clone();
        for &(cycle, words) in pending_tail {
            let time_ps = cycle.saturating_sub(origin_cycle).saturating_mul(period_ps);
            let value = extract_hardware_signal_value(words, self.spec.lsb, self.spec.width);
            if let Some(last) = combined_tail.last_mut() {
                if last.time_ps == time_ps {
                    last.value = value;
                    let prev_same = if combined_tail.len() >= 2 {
                        combined_tail[combined_tail.len() - 2].value
                            == combined_tail[combined_tail.len() - 1].value
                    } else {
                        self.frozen_blocks
                            .back()
                            .is_some_and(|b| b.last_value_eq(&combined_tail[0].value))
                    };
                    if prev_same {
                        combined_tail.pop();
                    }
                    continue;
                }
                if last.value == value {
                    continue;
                }
            } else if self
                .frozen_blocks
                .back()
                .is_some_and(|b| b.last_value_eq(&value))
            {
                continue;
            }
            combined_tail.push(Transition { time_ps, value });
        }

        let mut blocks = Vec::with_capacity(self.frozen_blocks.len() + 2);
        blocks.extend(self.frozen_blocks.iter().cloned());
        if combined_tail.len() <= TRANSITION_BLOCK_SIZE {
            if let Some(tail_block) = TransitionBlock::from_vec(combined_tail) {
                blocks.push(Arc::new(tail_block));
            }
        } else {
            let mut rest = combined_tail;
            while !rest.is_empty() {
                let next = if rest.len() > TRANSITION_BLOCK_SIZE {
                    rest.split_off(TRANSITION_BLOCK_SIZE)
                } else {
                    Vec::new()
                };
                if let Some(block) = TransitionBlock::from_vec(rest) {
                    blocks.push(Arc::new(block));
                }
                rest = next;
            }
        }
        WaveTransitions::from_blocks(blocks)
    }
}

/// Incremental, bounded-memory hardware waveform builder for background streaming workers.
///
/// Appends decoded `(cycle, words)` samples incrementally into per-signal immutable
/// [`TransitionBlock`] chains so publishing 144 Hz oscilloscope frames shares all
/// completed blocks via `Arc` without cloning transition history or doing any work
/// on the UI thread.
pub struct StreamingWaveformBuilder {
    clock_period_ps: u64,
    max_transitions_per_signal: usize,
    tracks: Vec<StreamingSignalTrack>,
    origin_cycle: Option<u64>,
    last_cycle: Option<u64>,
}

impl StreamingWaveformBuilder {
    pub fn new(
        specs: Vec<HardwareSignalSpec>,
        clock_period_ps: u64,
        max_transitions_per_signal: usize,
    ) -> Self {
        let tracks = specs.into_iter().map(StreamingSignalTrack::new).collect();
        Self {
            clock_period_ps: clock_period_ps.max(1),
            max_transitions_per_signal: max_transitions_per_signal.max(TRANSITION_BLOCK_SIZE),
            tracks,
            origin_cycle: None,
            last_cycle: None,
        }
    }

    #[inline]
    pub fn has_samples(&self) -> bool {
        self.origin_cycle.is_some()
    }

    #[inline]
    pub fn cycle_span(&self) -> u64 {
        match (self.origin_cycle, self.last_cycle) {
            (Some(first), Some(last)) => last.saturating_sub(first).saturating_add(1),
            _ => 0,
        }
    }

    /// Appends one decoded hardware sample incrementally across all active probe signals.
    pub fn push_sample(&mut self, cycle: u64, words: &[u32]) {
        let origin = *self.origin_cycle.get_or_insert(cycle);
        self.last_cycle = Some(self.last_cycle.map_or(cycle, |prev| prev.max(cycle)));
        let time_ps = cycle
            .saturating_sub(origin)
            .saturating_mul(self.clock_period_ps);
        let cap = self.max_transitions_per_signal;
        for track in &mut self.tracks {
            let value = extract_hardware_signal_value(words, track.spec.lsb, track.spec.width);
            track.push_value(time_ps, value, cap);
        }
    }

    /// Advances the timeline end cycle in O(1) (for hardware RLE repeats of unchanged state).
    #[inline]
    pub fn advance_to_cycle(&mut self, cycle: u64) {
        if self.origin_cycle.is_some() {
            self.last_cycle = Some(self.last_cycle.map_or(cycle, |prev| prev.max(cycle)));
        }
    }

    /// Publishes an immutable [`LoadedWaveform`] snapshot sharing all frozen [`TransitionBlock`]s.
    pub fn snapshot(
        &mut self,
        pending_tail: &[(u64, &[u32])],
        pending_end_cycle: Option<u64>,
        overflow_gaps: Vec<OverflowGap>,
    ) -> LoadedWaveform {
        let period = self.clock_period_ps;
        let origin = self
            .origin_cycle
            .or_else(|| pending_tail.first().map(|&(c, _)| c));
        let Some(origin_cycle) = origin else {
            return LoadedWaveform {
                start_time_ps: 0,
                duration_ps: period,
                clock_period_ps: Some(period),
                clock_rising_edges_ps: Vec::new(),
                groups: Vec::new(),
                trigger_marker: None,
                overflow_gaps,
            };
        };

        let mut last_cycle = self.last_cycle.unwrap_or(origin_cycle);
        if let Some(&(tail_last, _)) = pending_tail.last() {
            last_cycle = last_cycle.max(tail_last);
        }
        if let Some(end_c) = pending_end_cycle {
            last_cycle = last_cycle.max(end_c);
        }
        let cycle_span = last_cycle.saturating_sub(origin_cycle);
        let duration_ps = cycle_span
            .saturating_add(1)
            .saturating_mul(period)
            .max(period);

        let mut start_time_ps = 0u64;
        let mut any_evicted = false;
        let mut wave_signals = Vec::with_capacity(self.tracks.len());
        for track in &mut self.tracks {
            let transitions = track.snapshot_transitions(origin_cycle, period, pending_tail);
            if track.evicted_any {
                any_evicted = true;
                if let Some(first_t) = transitions
                    .first()
                    .map(|t| t.time_ps)
                    .or_else(|| track.first_time_ps())
                {
                    start_time_ps = start_time_ps.max(first_t);
                }
            }
            let is_static = transitions.len() <= 1;
            wave_signals.push(WaveSignal {
                id: track.id.clone(),
                name: track.spec.name.clone(),
                full_path: track.spec.full_path.clone(),
                bits: track.spec.width.max(1),
                signed: track.spec.signed,
                role: SignalRole::Internal,
                is_clock: false,
                is_static,
                default_radix: track.spec.default_radix,
                transitions,
                children: Vec::new(),
            });
        }
        start_time_ps = start_time_ps.min(duration_ps.saturating_sub(period));

        let rising_edges = if !any_evicted && cycle_span <= 65_535 {
            (0..=cycle_span).map(|c| c.saturating_mul(period)).collect()
        } else {
            Vec::new()
        };

        let group = WaveGroup {
            id: "hw_debugger".to_owned(),
            label: "Hardware Probes".to_owned(),
            default_expanded: true,
            signals: wave_signals,
            subgroups: Vec::new(),
        };
        let mut groups = vec![group];
        groups.retain(|g| !group_is_empty(g));

        LoadedWaveform {
            start_time_ps,
            duration_ps,
            clock_period_ps: Some(period),
            clock_rising_edges_ps: rising_edges,
            groups,
            trigger_marker: None,
            overflow_gaps,
        }
    }
}
