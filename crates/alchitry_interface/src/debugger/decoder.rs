//! Protocol v2 sparse and incremental streaming sample decoders plus host-side
//! butterfly compactor routing solver for the Alchitry in-chip hardware debugger.

use std::collections::VecDeque;

use crate::error::{InterfaceError, Result};

use super::protocol::{
    BYTE_TOK_FULL, BYTE_TOK_KEYFRAME, BYTE_TOK_KEYFRAME_PREV, BYTE_TOK_PAD, BYTE_TOK_TRIG,
    CAP_FLEX_BYTE, CAP_FLEX_POW2, CAP_RLE_BYTE_STREAM, CAP_RLE_WORD, CaptureState, CoreInfo,
    CoreStatus, RawGapRecord, TriggerRule, WORD_RLE_TRIG_MARKER, encode_basic_trigger_rules,
    pack_byte_aligned_bits,
};

/// Default upper bound on retained value-change transitions in a rolling
/// streaming capture buffer. Idle RLE runs take O(1) entries regardless of
/// cycle span, so this only bounds rapidly toggling signals.
pub const DEFAULT_MAX_SPARSE_TRANSITIONS: usize = 250_000;

/// One decoded capture sample (arbitrary bit width packed into little-endian `u32` limbs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedSample {
    pub cycle: u64,
    pub words: Vec<u32>,
}

impl DecodedSample {
    /// Returns the boolean state of signal bit `bit_idx`.
    pub fn bit(&self, bit_idx: usize) -> bool {
        let limb = bit_idx / 32;
        let offset = bit_idx % 32;
        self.words
            .get(limb)
            .is_some_and(|w| ((w >> offset) & 1) != 0)
    }

    /// Extracts up to 64 contiguous bits `[lsb .. lsb + width)` as a `u64`.
    pub fn slice_u64(&self, lsb: usize, width: usize) -> u64 {
        let mut val = 0u64;
        for i in 0..width.min(64) {
            if self.bit(lsb + i) {
                val |= 1u64 << i;
            }
        }
        val
    }
}

/// One exact cycle-aligned streaming overflow gap inside a [`DecodedCapture`].
///
/// The dropped interval spans capture cycles `[start_cycle, end_cycle)`
/// (`end_cycle - start_cycle == dropped_cycles`), and resumed samples begin at
/// exact cycle `end_cycle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedOverflowGap {
    pub start_cycle: u64,
    pub end_cycle: u64,
    pub dropped_cycles: u64,
}

/// Decoded capture trace ready for waveform conversion or CLI inspection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedCapture {
    pub probe_width: usize,
    pub samples: Vec<DecodedSample>,
    /// Index into `samples` where the trigger fired (if present inside the retained buffer).
    pub trigger_index: Option<usize>,
    pub total_samples: u64,
    pub wrapped: bool,
    pub dropped_cycles: u64,
    /// Exact cycle-aligned streaming overflow gaps `[start_cycle, end_cycle)`.
    pub overflow_gaps: Vec<DecodedOverflowGap>,
}

impl DecodedCapture {
    /// Returns the number of captured sample cycles spanned by `self.samples` and `self.overflow_gaps`.
    /// Works identically for dense per-cycle captures and sparse change-only captures.
    pub fn captured_cycle_count(&self) -> u64 {
        let first = match (
            self.samples.first().map(|s| s.cycle),
            self.overflow_gaps.first().map(|g| g.start_cycle),
        ) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => return 0,
        };
        let last_end = self
            .samples
            .last()
            .map(|s| s.cycle.saturating_add(1))
            .unwrap_or(first)
            .max(
                self.overflow_gaps
                    .last()
                    .map(|g| g.end_cycle)
                    .unwrap_or(first),
            );
        last_end.saturating_sub(first)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingGap {
    at_decoded_sample: u64,
    dropped_cycles: u64,
}

/// Maps accepted pre-packing/pre-RLE sample indices to exact wall-clock capture
/// cycles across one or more streaming overflow gaps.
#[derive(Clone, Debug, Default)]
struct GapTimeline {
    decoded_sample: u64,
    wall_cycle: u64,
    record_cursor: u64,
    resolved_dropped_total: u64,
    pending: VecDeque<PendingGap>,
    resolved: VecDeque<DecodedOverflowGap>,
    force_next_sample: bool,
    incremental_mode: bool,
}

impl GapTimeline {
    fn new(start_cycle: u64) -> Self {
        Self {
            decoded_sample: 0,
            wall_cycle: start_cycle,
            record_cursor: 0,
            resolved_dropped_total: 0,
            pending: VecDeque::new(),
            resolved: VecDeque::new(),
            force_next_sample: false,
            incremental_mode: false,
        }
    }

    fn push_raw_records(&mut self, records: &[RawGapRecord]) {
        for rec in records {
            self.record_cursor = self
                .record_cursor
                .saturating_add(u64::from(rec.accepted_delta));
            if rec.dropped_cycles > 0 {
                let dropped = u64::from(rec.dropped_cycles);
                if let Some(back) = self.pending.back_mut()
                    && back.at_decoded_sample == self.record_cursor
                {
                    back.dropped_cycles = back.dropped_cycles.saturating_add(dropped);
                } else {
                    self.pending.push_back(PendingGap {
                        at_decoded_sample: self.record_cursor,
                        dropped_cycles: dropped,
                    });
                }
            }
        }
    }

    fn flush_due_gaps(&mut self) {
        while let Some(&front) = self.pending.front() {
            if front.at_decoded_sample > self.decoded_sample {
                break;
            }
            self.pending.pop_front();
            let start = self.wall_cycle;
            let end = start.saturating_add(front.dropped_cycles);
            if let Some(last) = self.resolved.back_mut()
                && last.end_cycle == start
            {
                last.end_cycle = end;
                last.dropped_cycles = last.dropped_cycles.saturating_add(front.dropped_cycles);
            } else {
                self.resolved.push_back(DecodedOverflowGap {
                    start_cycle: start,
                    end_cycle: end,
                    dropped_cycles: front.dropped_cycles,
                });
            }
            self.wall_cycle = end;
            self.resolved_dropped_total = self
                .resolved_dropped_total
                .saturating_add(front.dropped_cycles);
            self.force_next_sample = true;
        }
    }

    fn prune_before(&mut self, first_retained_cycle: Option<u64>) {
        if self.incremental_mode {
            return;
        }
        let Some(first) = first_retained_cycle else {
            return;
        };
        while self.resolved.front().is_some_and(|g| g.end_cycle <= first) {
            self.resolved.pop_front();
        }
    }

    fn emit_one(
        &mut self,
        words: Vec<u32>,
        force_trig: bool,
        buf: &mut SparseSampleBuffer,
    ) -> Option<usize> {
        self.flush_due_gaps();
        let force = force_trig || self.force_next_sample;
        self.force_next_sample = false;
        let trig_idx = if force {
            let idx = buf.push_forced(self.wall_cycle, words);
            force_trig.then_some(idx)
        } else {
            buf.push(self.wall_cycle, words);
            None
        };
        self.prune_before(buf.first_retained_cycle());
        self.decoded_sample = self.decoded_sample.saturating_add(1);
        self.wall_cycle = self.wall_cycle.saturating_add(1);
        trig_idx
    }

    fn emit_uniform_repeat(
        &mut self,
        sample: &[u32],
        total_cycles: u64,
        buf: &mut SparseSampleBuffer,
    ) {
        let mut remaining = total_cycles;
        while remaining > 0 {
            self.flush_due_gaps();
            let chunk = match self.pending.front() {
                Some(&front) if front.at_decoded_sample > self.decoded_sample => {
                    remaining.min(front.at_decoded_sample - self.decoded_sample)
                }
                _ => remaining,
            };
            let force = self.force_next_sample;
            self.force_next_sample = false;
            if force {
                buf.push_forced(self.wall_cycle, sample.to_vec());
            } else {
                buf.push(self.wall_cycle, sample.to_vec());
            }
            self.prune_before(buf.first_retained_cycle());
            if chunk > 1 {
                buf.advance_repeat(chunk - 1);
            }
            self.decoded_sample = self.decoded_sample.saturating_add(chunk);
            self.wall_cycle = self.wall_cycle.saturating_add(chunk);
            remaining -= chunk;
        }
    }

    fn has_gap_within(&self, count: u64) -> bool {
        self.pending
            .front()
            .is_some_and(|g| g.at_decoded_sample < self.decoded_sample.saturating_add(count))
    }

    fn snapshot_gaps(&self, first_retained_cycle: Option<u64>) -> Vec<DecodedOverflowGap> {
        let Some(first) = first_retained_cycle else {
            return self.resolved.iter().copied().collect();
        };
        self.resolved
            .iter()
            .filter_map(|&g| {
                if g.end_cycle <= first {
                    None
                } else {
                    let start_cycle = g.start_cycle.max(first);
                    let dropped = g.end_cycle.saturating_sub(start_cycle);
                    (dropped > 0).then_some(DecodedOverflowGap {
                        start_cycle,
                        end_cycle: g.end_cycle,
                        dropped_cycles: dropped,
                    })
                }
            })
            .collect()
    }
}

/// Change-only rolling sample buffer that stores value transitions plus the
/// latest endpoint sample, allowing multi-billion-cycle RLE runs to be tracked
/// in O(1) time and O(1) memory.
#[derive(Clone, Debug)]
struct SparseSampleBuffer {
    samples: VecDeque<DecodedSample>,
    last_sample: Option<DecodedSample>,
    max_transitions: Option<usize>,
}

impl SparseSampleBuffer {
    fn new(max_transitions: Option<usize>) -> Self {
        Self {
            samples: VecDeque::new(),
            last_sample: None,
            max_transitions,
        }
    }

    fn push(&mut self, cycle: u64, words: Vec<u32>) {
        if let Some(last) = self.last_sample.as_mut()
            && last.words == words
        {
            if cycle > last.cycle {
                last.cycle = cycle;
            }
            return;
        }
        let sample = DecodedSample { cycle, words };
        self.samples.push_back(sample.clone());
        if let Some(cap) = self.max_transitions {
            let cap = cap.max(1);
            while self.samples.len() > cap {
                self.samples.pop_front();
            }
        }
        self.last_sample = Some(sample);
    }

    /// Forces `sample` to be stored in `samples` even if its value matches the
    /// previous sample (used to preserve exact trigger indices).
    fn push_forced(&mut self, cycle: u64, words: Vec<u32>) -> usize {
        if let Some(back) = self.samples.back_mut()
            && back.cycle == cycle
        {
            back.words = words.clone();
            self.last_sample = Some(DecodedSample { cycle, words });
            return self.samples.len() - 1;
        }
        let sample = DecodedSample { cycle, words };
        self.samples.push_back(sample.clone());
        if let Some(cap) = self.max_transitions {
            let cap = cap.max(1);
            while self.samples.len() > cap {
                self.samples.pop_front();
            }
        }
        self.last_sample = Some(sample);
        self.samples.len() - 1
    }

    fn advance_repeat(&mut self, repeat_cycles: u64) {
        if repeat_cycles == 0 {
            return;
        }
        if let Some(last) = self.last_sample.as_mut() {
            last.cycle = last.cycle.saturating_add(repeat_cycles);
        }
    }

    fn first_retained_cycle(&self) -> Option<u64> {
        self.samples.front().map(|s| s.cycle)
    }

    fn cycle_count(&self) -> u64 {
        match (self.samples.front(), self.last_sample.as_ref()) {
            (Some(first), Some(last)) => last.cycle.saturating_sub(first.cycle).saturating_add(1),
            _ => 0,
        }
    }

    fn snapshot_samples(&self) -> Vec<DecodedSample> {
        let needs_tail = match (self.samples.back(), self.last_sample.as_ref()) {
            (Some(back), Some(last)) => last.cycle > back.cycle,
            (None, Some(_)) => true,
            _ => false,
        };
        let mut out = Vec::with_capacity(self.samples.len() + usize::from(needs_tail));
        out.extend(self.samples.iter().cloned());
        if needs_tail && let Some(last) = self.last_sample.as_ref() {
            out.push(last.clone());
        }
        out
    }
}

/// Computes the static LSB-first inverse-butterfly routing select bits for a
/// `probe_width`-bit compactor packing enabled signals contiguously to `[0..K)`.
///
/// Returned order: stage `0` (shift 1) mux selects `0 .. W-2`, then stage `1`
/// (shift 2) selects `0 .. W-3`, ..., up to stage `ceil(log2(W)) - 1`.
pub fn compute_compactor_routing(enable_mask: &[bool], out_width: usize) -> Result<Vec<bool>> {
    let w = enable_mask.len();
    if w == 0 {
        return Err(InterfaceError::InvalidArgument(
            "enable_mask must not be empty".into(),
        ));
    }
    let active_count = enable_mask.iter().filter(|&&b| b).count();
    if active_count > out_width {
        return Err(InterfaceError::InvalidArgument(format!(
            "enabled bit count ({active_count}) exceeds capture width ({out_width})"
        )));
    }
    if w == 1 {
        return Ok(Vec::new());
    }

    let stages = (usize::BITS - (w - 1).leading_zeros()) as usize;
    let mut active_bits: Vec<(usize, usize)> = Vec::with_capacity(active_count);
    let mut target = 0usize;
    for (idx, &enabled) in enable_mask.iter().enumerate() {
        if enabled {
            active_bits.push((idx, idx - target));
            target += 1;
        }
    }

    let mut routing = Vec::new();
    for s in 0..stages {
        let stride = 1usize << s;
        let mux_count = w.saturating_sub(stride);
        let mut stage_sel = vec![false; mux_count];

        for (pos, dist) in &mut active_bits {
            if (*dist & stride) != 0 {
                let dst = *pos - stride;
                stage_sel[dst] = true;
                *pos = dst;
                *dist -= stride;
            }
        }
        routing.extend(stage_sel);
    }

    Ok(routing)
}

/// Encodes byte-aligned daisy-chained config bytes for `host -> dbg_compactor -> dbg_trigger_basic`.
///
/// Trigger bytes are shifted first so they pass through `dbg_compactor` into
/// `dbg_trigger_basic`; compactor routing bytes follow immediately after.
pub fn encode_compactor_config(
    rules: &[TriggerRule],
    enable_mask: &[bool],
    capture_width: usize,
) -> Result<Vec<u8>> {
    if rules.len() > enable_mask.len() {
        return Err(InterfaceError::InvalidArgument(format!(
            "trigger rule count ({}) exceeds enable_mask length ({})",
            rules.len(),
            enable_mask.len()
        )));
    }
    let trig_bytes = encode_basic_trigger_rules(rules);
    let comp_bits = compute_compactor_routing(enable_mask, capture_width)?;
    let comp_bytes = pack_byte_aligned_bits(&comp_bits);
    let mut out = Vec::with_capacity(trig_bytes.len() + comp_bytes.len());
    out.extend_from_slice(&trig_bytes);
    out.extend_from_slice(&comp_bytes);
    Ok(out)
}

/// Computes `(k_active, log2_k)` for `REG_PACK_CFG` in `PowerOfTwo` flexible buffer mode.
pub fn pow2_pack_params(enable_mask: &[bool]) -> Result<(u16, u8)> {
    let k_active = enable_mask.iter().filter(|&&b| b).count();
    if k_active == 0 {
        return Err(InterfaceError::InvalidArgument(
            "at least one signal bit must be enabled for capture".into(),
        ));
    }
    let k_pow2 = k_active.next_power_of_two();
    let log2_k = k_pow2.trailing_zeros() as u8;
    Ok((k_active as u16, log2_k))
}

/// Describes how each decoded fixed-width sample word maps back into `probe_width` bits.
#[derive(Clone, Debug)]
enum SampleUnpacker {
    /// Fixed `probe_width` pass-through (no compactor or sub-word packing).
    Identity {
        probe_width: usize,
        last_word_mask: u32,
    },
    /// `dbg_compactor` + `dbg_packer_pow2` (packs `lanes = capture_width / k_pow2` samples per word).
    Pow2 {
        probe_width: usize,
        active_indices: Vec<usize>,
        k_pow2: usize,
        lanes: usize,
    },
    /// `dbg_compactor` + `dbg_sub_byte_packer` (`k in 1..=4` packs 8/4/2 samples into 1 byte; `k >= 5` is 1 sample per `ceil(k/8)` bytes).
    ByteExact {
        probe_width: usize,
        active_indices: Vec<usize>,
        lane_bits: usize,
        lanes: usize,
    },
}

impl SampleUnpacker {
    fn from_info(info: &CoreInfo, enable_mask: &[bool]) -> Result<Self> {
        let probe_width = usize::from(info.probe_width).max(1);
        let capture_width = usize::from(info.capture_width).max(1);
        let mut mask = enable_mask.to_vec();
        mask.resize(probe_width, false);

        if info.has_cap(CAP_FLEX_POW2) {
            let active_indices: Vec<usize> = mask
                .iter()
                .enumerate()
                .filter_map(|(i, &en)| en.then_some(i))
                .collect();
            let k = active_indices.len();
            if k == 0 || k > capture_width {
                return Err(InterfaceError::InvalidArgument(format!(
                    "Pow2 decode requires 1..={capture_width} enabled bits (got {k})"
                )));
            }
            let k_pow2 = k.next_power_of_two().min(capture_width);
            let lanes = (capture_width / k_pow2).max(1);
            Ok(Self::Pow2 {
                probe_width,
                active_indices,
                k_pow2,
                lanes,
            })
        } else if info.has_cap(CAP_FLEX_BYTE) {
            let active_indices: Vec<usize> = mask
                .iter()
                .enumerate()
                .filter_map(|(i, &en)| en.then_some(i))
                .collect();
            let k = active_indices.len();
            if k == 0 || k > capture_width {
                return Err(InterfaceError::InvalidArgument(format!(
                    "Byte-Exact decode requires 1..={capture_width} enabled bits (got {k})"
                )));
            }
            let (lane_bits, lanes) = match k {
                1 => (1, 8),
                2 => (2, 4),
                3 | 4 => (4, 2),
                _ => (k, 1),
            };
            Ok(Self::ByteExact {
                probe_width,
                active_indices,
                lane_bits,
                lanes,
            })
        } else {
            let last_word_mask = if probe_width.is_multiple_of(32) {
                u32::MAX
            } else {
                (1u32 << (probe_width % 32)) - 1
            };
            Ok(Self::Identity {
                probe_width,
                last_word_mask,
            })
        }
    }

    fn probe_width(&self) -> usize {
        match self {
            Self::Identity { probe_width, .. }
            | Self::Pow2 { probe_width, .. }
            | Self::ByteExact { probe_width, .. } => *probe_width,
        }
    }

    fn lanes(&self) -> usize {
        match self {
            Self::Identity { .. } => 1,
            Self::Pow2 { lanes, .. } | Self::ByteExact { lanes, .. } => *lanes,
        }
    }

    /// Unpacks one raw captured word (little-endian `u32` limbs) into `lanes` scattered samples.
    fn unpack_u32_word(&self, raw: &[u32]) -> Vec<Vec<u32>> {
        match self {
            Self::Identity {
                probe_width,
                last_word_mask,
            } => {
                let limbs = probe_width.div_ceil(32);
                let mut words = vec![0u32; limbs];
                for (dst, &src) in words.iter_mut().zip(raw.iter()) {
                    *dst = src;
                }
                if let Some(last) = words.last_mut() {
                    *last &= *last_word_mask;
                }
                vec![words]
            }
            Self::Pow2 {
                probe_width,
                active_indices,
                k_pow2,
                lanes,
            } => {
                let out_limbs = probe_width.div_ceil(32);
                let mut out = Vec::with_capacity(*lanes);
                for lane in 0..*lanes {
                    let base = lane * *k_pow2;
                    let mut sample = vec![0u32; out_limbs];
                    for (bit_pos, &orig_bit) in active_indices.iter().enumerate() {
                        let abs = base + bit_pos;
                        if raw
                            .get(abs / 32)
                            .is_some_and(|w| ((w >> (abs % 32)) & 1) != 0)
                        {
                            sample[orig_bit / 32] |= 1u32 << (orig_bit % 32);
                        }
                    }
                    out.push(sample);
                }
                out
            }
            Self::ByteExact {
                probe_width,
                active_indices,
                lane_bits,
                lanes,
            } => {
                let out_limbs = probe_width.div_ceil(32);
                let mut out = Vec::with_capacity(*lanes);
                for lane in 0..*lanes {
                    let base = lane * *lane_bits;
                    let mut sample = vec![0u32; out_limbs];
                    for (bit_pos, &orig_bit) in active_indices.iter().enumerate() {
                        let abs = base + bit_pos;
                        if raw
                            .get(abs / 32)
                            .is_some_and(|w| ((w >> (abs % 32)) & 1) != 0)
                        {
                            sample[orig_bit / 32] |= 1u32 << (orig_bit % 32);
                        }
                    }
                    out.push(sample);
                }
                out
            }
        }
    }

    fn unpack_bytes(&self, bytes: &[u8]) -> Vec<Vec<u32>> {
        let mut limbs = vec![0u32; bytes.len().div_ceil(4).max(1)];
        for (i, &b) in bytes.iter().enumerate() {
            limbs[i / 4] |= u32::from(b) << ((i % 4) * 8);
        }
        self.unpack_u32_word(&limbs)
    }

    /// Emits one unpacked word into `buf`, returning `Some(trigger_index)` if `force_trig` is set.
    fn emit_samples(
        samples: &[Vec<u32>],
        force_trig: bool,
        timeline: &mut GapTimeline,
        buf: &mut SparseSampleBuffer,
    ) -> Option<usize> {
        let mut trig_idx = None;
        for (i, s) in samples.iter().enumerate() {
            if let Some(ti) = timeline.emit_one(s.clone(), force_trig && i == 0, buf) {
                trig_idx = Some(ti);
            }
        }
        trig_idx
    }

    /// Repeats a previously unpacked multi-lane word `repeat_words` times in O(1) when
    /// all lanes inside the word are identical (splitting cleanly across any streaming
    /// overflow gaps), or expands non-uniform packed lanes accurately across gaps.
    fn emit_repeat(
        prev_samples: &[Vec<u32>],
        repeat_words: u64,
        timeline: &mut GapTimeline,
        buf: &mut SparseSampleBuffer,
    ) {
        if repeat_words == 0 || prev_samples.is_empty() {
            return;
        }
        let lanes = prev_samples.len() as u64;
        let total_cycles = repeat_words.saturating_mul(lanes);
        let all_equal = prev_samples.iter().all(|s| s == &prev_samples[0]);
        if all_equal {
            timeline.emit_uniform_repeat(&prev_samples[0], total_cycles, buf);
            return;
        }

        let max_expand = buf.max_transitions.unwrap_or(200_000) as u64;
        if !timeline.has_gap_within(total_cycles) && !timeline.force_next_sample {
            // Fast path: no gap overlaps this non-uniform multi-lane repeat.
            let expand_words = repeat_words.min(max_expand.div_ceil(lanes).max(1));
            let skip_words = repeat_words - expand_words;
            if skip_words > 0 {
                let skip_cycles = skip_words.saturating_mul(lanes);
                buf.advance_repeat(skip_cycles);
                timeline.decoded_sample = timeline.decoded_sample.saturating_add(skip_cycles);
                timeline.wall_cycle = timeline.wall_cycle.saturating_add(skip_cycles);
            }
            for _ in 0..expand_words {
                for s in prev_samples {
                    timeline.emit_one(s.clone(), false, buf);
                }
            }
            return;
        }

        // Gap-aware path for non-uniform multi-lane repeats: split cleanly at each gap boundary.
        let mut remaining = total_cycles;
        let mut lane_offset = 0usize;
        let lanes_usize = prev_samples.len();
        while remaining > 0 {
            timeline.flush_due_gaps();
            let mut chunk = match timeline.pending.front() {
                Some(&front) if front.at_decoded_sample > timeline.decoded_sample => {
                    remaining.min(front.at_decoded_sample - timeline.decoded_sample)
                }
                _ => remaining,
            };
            let mut skip = chunk.saturating_sub(max_expand);
            if skip > 0 {
                if timeline.force_next_sample {
                    // Establish the first post-gap sample at gap.end_cycle before advancing
                    // so buf.last_sample (from before the gap) never bleeds into the gap.
                    timeline.emit_one(prev_samples[lane_offset].clone(), false, buf);
                    lane_offset = (lane_offset + 1) % lanes_usize;
                    remaining -= 1;
                    chunk -= 1;
                    skip -= 1;
                }
                if skip > 0 {
                    buf.advance_repeat(skip);
                    timeline.decoded_sample = timeline.decoded_sample.saturating_add(skip);
                    timeline.wall_cycle = timeline.wall_cycle.saturating_add(skip);
                    lane_offset = (lane_offset + (skip % lanes) as usize) % lanes_usize;
                    remaining -= skip;
                    chunk -= skip;
                }
            }
            for _ in 0..chunk {
                timeline.emit_one(prev_samples[lane_offset].clone(), false, buf);
                lane_offset = (lane_offset + 1) % lanes_usize;
            }
            remaining -= chunk;
        }
    }
}

/// Reconstructs the relative BRAM entry index where `status.trigger_pos` landed
/// inside the retained circular window `[first_entry .. first_entry + entry_count)`.
fn resolve_trigger_entry(status: &CoreStatus, entry_count: usize) -> Option<usize> {
    if entry_count == 0 || status.state != CaptureState::Done {
        return None;
    }
    let first_entry = status.sample_count.saturating_sub(entry_count as u64);
    let trig_lo = u64::from(status.trigger_pos);
    let base_hi = status.sample_count & !0xFFFF_FFFFu64;
    let mut trig_entry = base_hi | trig_lo;
    if trig_entry > status.sample_count {
        trig_entry = trig_entry.saturating_sub(1u64 << 32);
    }
    if trig_entry >= first_entry && trig_entry < first_entry + entry_count as u64 {
        Some((trig_entry - first_entry) as usize)
    } else {
        None
    }
}

// ============================================================================
// Decoder 1: Raw / Pow2 Word Decoder (RLE = Off, Buffer = None | PowerOfTwo)
// ============================================================================

struct RawWordDecoder {
    unpacker: SampleUnpacker,
    words_per_entry: usize,
    pending_words: Vec<u32>,
    timeline: GapTimeline,
    buf: SparseSampleBuffer,
}

impl RawWordDecoder {
    fn new(info: &CoreInfo, enable_mask: &[bool], max_transitions: Option<usize>) -> Result<Self> {
        let unpacker = SampleUnpacker::from_info(info, enable_mask)?;
        let words_per_entry = usize::from(info.ram_width).div_ceil(32).max(1);
        Ok(Self {
            unpacker,
            words_per_entry,
            pending_words: Vec::new(),
            timeline: GapTimeline::new(0),
            buf: SparseSampleBuffer::new(max_transitions),
        })
    }

    fn push_words(&mut self, words: &[u32]) {
        let mut combined = Vec::new();
        let slice: &[u32] = if self.pending_words.is_empty() {
            words
        } else {
            combined.reserve(self.pending_words.len() + words.len());
            combined.extend_from_slice(&self.pending_words);
            combined.extend_from_slice(words);
            self.pending_words.clear();
            &combined
        };
        let mut chunks = slice.chunks_exact(self.words_per_entry);
        for chunk in &mut chunks {
            let samples = self.unpacker.unpack_u32_word(chunk);
            SampleUnpacker::emit_samples(&samples, false, &mut self.timeline, &mut self.buf);
        }
        self.pending_words.extend_from_slice(chunks.remainder());
    }

    fn snapshot(&self, status: &CoreStatus) -> DecodedCapture {
        let samples = self.buf.snapshot_samples();
        let overflow_gaps = self
            .timeline
            .snapshot_gaps(samples.first().map(|s| s.cycle));
        DecodedCapture {
            probe_width: self.unpacker.probe_width(),
            samples,
            trigger_index: None,
            total_samples: status
                .sample_count
                .max(self.buf.cycle_count())
                .max(self.timeline.wall_cycle),
            wrapped: status.wrapped,
            dropped_cycles: self
                .timeline
                .resolved_dropped_total
                .max(u64::from(status.dropped_cycles)),
            overflow_gaps,
        }
    }

    fn decode_batch(
        info: &CoreInfo,
        enable_mask: &[bool],
        raw_words: &[u32],
        status: &CoreStatus,
    ) -> Result<DecodedCapture> {
        let unpacker = SampleUnpacker::from_info(info, enable_mask)?;
        let words_per_entry = usize::from(info.ram_width).div_ceil(32).max(1);
        if !raw_words.len().is_multiple_of(words_per_entry) {
            return Err(InterfaceError::InvalidArgument(format!(
                "raw stream word count ({}) is not a multiple of words_per_entry ({words_per_entry})",
                raw_words.len()
            )));
        }
        let entry_count = raw_words.len() / words_per_entry;
        let lanes = unpacker.lanes() as u64;
        let first_entry = status.sample_count.saturating_sub(entry_count as u64);
        let trig_entry = resolve_trigger_entry(status, entry_count);

        let mut buf = SparseSampleBuffer::new(None);
        let mut timeline = GapTimeline::new(first_entry.saturating_mul(lanes));
        let mut trigger_index = None;

        for (idx, chunk) in raw_words.chunks_exact(words_per_entry).enumerate() {
            let samples = unpacker.unpack_u32_word(chunk);
            let is_trig = trig_entry == Some(idx);
            if let Some(ti) =
                SampleUnpacker::emit_samples(&samples, is_trig, &mut timeline, &mut buf)
            {
                trigger_index = Some(ti);
            }
        }

        Ok(DecodedCapture {
            probe_width: unpacker.probe_width(),
            samples: buf.snapshot_samples(),
            trigger_index,
            total_samples: status
                .sample_count
                .saturating_mul(lanes)
                .max(buf.cycle_count()),
            wrapped: status.wrapped,
            dropped_cycles: u64::from(status.dropped_cycles),
            overflow_gaps: Vec::new(),
        })
    }
}

// ============================================================================
// Decoder 2: Word-RLE Coalescer Decoder (RLE = Word, Buffer = None | PowerOfTwo)
// ============================================================================

struct WordRleDecoder {
    unpacker: SampleUnpacker,
    capture_width: usize,
    extra_words: usize,
    pending_header_run: Option<u64>,
    pending_data: Vec<u32>,
    next_is_trig: bool,
    trigger_index: Option<usize>,
    prev_samples: Option<Vec<Vec<u32>>>,
    timeline: GapTimeline,
    buf: SparseSampleBuffer,
}

impl WordRleDecoder {
    fn new(info: &CoreInfo, enable_mask: &[bool], max_transitions: Option<usize>) -> Result<Self> {
        let unpacker = SampleUnpacker::from_info(info, enable_mask)?;
        let capture_width = usize::from(info.capture_width).max(1);
        let extra_words = if capture_width <= 24 {
            0
        } else {
            capture_width.div_ceil(32)
        };
        Ok(Self {
            unpacker,
            capture_width,
            extra_words,
            pending_header_run: None,
            pending_data: Vec::with_capacity(extra_words),
            next_is_trig: false,
            trigger_index: None,
            prev_samples: None,
            timeline: GapTimeline::new(0),
            buf: SparseSampleBuffer::new(max_transitions),
        })
    }

    fn emit_data_word(&mut self, inline_run: u64, raw_word: &[u32]) {
        if inline_run > 0
            && let Some(prev) = self.prev_samples.as_deref()
        {
            SampleUnpacker::emit_repeat(prev, inline_run, &mut self.timeline, &mut self.buf);
        }
        let samples = self.unpacker.unpack_u32_word(raw_word);
        let is_trig = self.next_is_trig;
        self.next_is_trig = false;
        if let Some(ti) =
            SampleUnpacker::emit_samples(&samples, is_trig, &mut self.timeline, &mut self.buf)
            && self.trigger_index.is_none()
        {
            self.trigger_index = Some(ti);
        }
        self.prev_samples = Some(samples);
    }

    fn push_words(&mut self, words: &[u32]) {
        for &w in words {
            if let Some(inline_run) = self.pending_header_run {
                self.pending_data.push(w);
                if self.pending_data.len() == self.extra_words {
                    let data = std::mem::take(&mut self.pending_data);
                    self.pending_header_run = None;
                    self.emit_data_word(inline_run, &data);
                }
                continue;
            }

            if w == WORD_RLE_TRIG_MARKER {
                self.next_is_trig = true;
            } else if (w & 0x8000_0000) != 0 {
                let count = u64::from(w & 0x7FFF_FFFF);
                if let Some(prev) = self.prev_samples.as_deref() {
                    SampleUnpacker::emit_repeat(prev, count, &mut self.timeline, &mut self.buf);
                }
            } else {
                let inline_run = u64::from((w >> 24) & 0x7F);
                if self.extra_words == 0 {
                    let mask = if self.capture_width >= 24 {
                        0x00FF_FFFF
                    } else {
                        (1u32 << self.capture_width) - 1
                    };
                    self.emit_data_word(inline_run, &[w & mask]);
                } else {
                    self.pending_header_run = Some(inline_run);
                    self.pending_data.clear();
                }
            }
        }
    }

    fn snapshot(&self, status: &CoreStatus) -> DecodedCapture {
        let samples = self.buf.snapshot_samples();
        let overflow_gaps = self
            .timeline
            .snapshot_gaps(samples.first().map(|s| s.cycle));
        DecodedCapture {
            probe_width: self.unpacker.probe_width(),
            samples,
            trigger_index: self.trigger_index,
            total_samples: self.buf.cycle_count().max(self.timeline.wall_cycle),
            wrapped: status.wrapped,
            dropped_cycles: self
                .timeline
                .resolved_dropped_total
                .max(u64::from(status.dropped_cycles)),
            overflow_gaps,
        }
    }
}

// ============================================================================
// Decoder 3: Byte-Stream Decoder (Raw Byte-Exact PAGED=0 & Paged RLE/Delta PAGED=1)
// ============================================================================

struct ByteStreamDecoder {
    unpacker: SampleUnpacker,
    paged: bool,
    /// Active bytes per sample (`ceil(k / 8)` for Byte-Exact, `ceil(capture_width / 8)` for None/Pow2).
    active_bytes: usize,
    mask_bytes: usize,
    queue: VecDeque<u8>,
    prev_bytes: Option<Vec<u8>>,
    prev_samples: Option<Vec<Vec<u32>>>,
    next_is_trig: bool,
    trigger_index: Option<usize>,
    timeline: GapTimeline,
    buf: SparseSampleBuffer,
}

impl ByteStreamDecoder {
    fn new(info: &CoreInfo, enable_mask: &[bool], max_transitions: Option<usize>) -> Result<Self> {
        let unpacker = SampleUnpacker::from_info(info, enable_mask)?;
        let capture_width = usize::from(info.capture_width).max(1);
        let num_bytes = capture_width.div_ceil(8);
        let mask_bytes = if num_bytes <= 4 {
            0
        } else if num_bytes <= 8 {
            1
        } else {
            2
        };
        let active_bytes = match &unpacker {
            SampleUnpacker::ByteExact { active_indices, .. } => active_indices.len().div_ceil(8),
            SampleUnpacker::Identity { .. } | SampleUnpacker::Pow2 { .. } => num_bytes,
        };
        let paged = info.has_cap(CAP_RLE_BYTE_STREAM);

        Ok(Self {
            unpacker,
            paged,
            active_bytes,
            mask_bytes,
            queue: VecDeque::new(),
            prev_bytes: None,
            prev_samples: None,
            next_is_trig: false,
            trigger_index: None,
            timeline: GapTimeline::new(0),
            buf: SparseSampleBuffer::new(max_transitions),
        })
    }

    fn push_words(&mut self, words: &[u32]) {
        self.queue.reserve(words.len() * 4);
        for &w in words {
            self.queue.extend(w.to_le_bytes());
        }
        self.drain_queue();
    }

    fn drain_queue(&mut self) {
        if !self.paged {
            while self.queue.len() >= self.active_bytes {
                let mut sample_bytes = Vec::with_capacity(self.active_bytes);
                for _ in 0..self.active_bytes {
                    sample_bytes.push(self.queue.pop_front().unwrap());
                }
                let samples = self.unpacker.unpack_bytes(&sample_bytes);
                SampleUnpacker::emit_samples(&samples, false, &mut self.timeline, &mut self.buf);
            }
            return;
        }

        while let Some(&b0) = self.queue.front() {
            if b0 == BYTE_TOK_PAD {
                self.queue.pop_front();
                continue;
            }

            if b0 == BYTE_TOK_TRIG {
                self.queue.pop_front();
                self.next_is_trig = true;
                continue;
            }

            if (b0 & 0x80) == 0 {
                // Short RLE (1 byte): repeats 1..=128
                self.queue.pop_front();
                let count = u64::from(b0 & 0x7F) + 1;
                if let Some(prev) = self.prev_samples.as_deref() {
                    SampleUnpacker::emit_repeat(prev, count, &mut self.timeline, &mut self.buf);
                }
                continue;
            }

            if (b0 & 0xC0) == 0x80 {
                // Long RLE (4 bytes): repeats 1..=2^30
                if self.queue.len() < 4 {
                    break;
                }
                let b0 = self.queue.pop_front().unwrap();
                let b1 = self.queue.pop_front().unwrap();
                let b2 = self.queue.pop_front().unwrap();
                let b3 = self.queue.pop_front().unwrap();
                let run_m1 = u64::from(b0 & 0x3F)
                    | (u64::from(b1) << 6)
                    | (u64::from(b2) << 14)
                    | (u64::from(b3) << 22);
                let count = run_m1 + 1;
                if let Some(prev) = self.prev_samples.as_deref() {
                    SampleUnpacker::emit_repeat(prev, count, &mut self.timeline, &mut self.buf);
                }
                continue;
            }

            if (b0 & 0xF0) == 0xC0 {
                // Sparse-Byte Delta
                if self.mask_bytes > 0 && b0 != 0xC0 {
                    // Corrupt delta header: discard 1 byte to resync
                    self.queue.pop_front();
                    self.next_is_trig = false;
                    continue;
                }
                let hdr_len = 1 + self.mask_bytes;
                if self.queue.len() < hdr_len {
                    break;
                }
                let mask: u16 = match self.mask_bytes {
                    0 => u16::from(b0 & 0x0F),
                    1 => u16::from(self.queue[1]),
                    _ => u16::from_le_bytes([self.queue[1], self.queue[2]]),
                };
                if (self.active_bytes < 16 && (mask >> self.active_bytes) != 0) || mask == 0 {
                    // Out-of-range or empty mask: discard 1 byte to resync
                    self.queue.pop_front();
                    self.next_is_trig = false;
                    continue;
                }
                let changed = mask.count_ones() as usize;
                let total_len = hdr_len + changed;
                if self.queue.len() < total_len {
                    break;
                }
                for _ in 0..hdr_len {
                    self.queue.pop_front();
                }
                let mut sample_bytes = self
                    .prev_bytes
                    .clone()
                    .unwrap_or_else(|| vec![0u8; self.active_bytes]);
                sample_bytes.resize(self.active_bytes, 0);
                for (byte_idx, slot) in sample_bytes.iter_mut().enumerate() {
                    if ((mask >> byte_idx) & 1) != 0 {
                        *slot = self.queue.pop_front().unwrap();
                    }
                }
                let samples = self.unpacker.unpack_bytes(&sample_bytes);
                let is_trig = self.next_is_trig;
                self.next_is_trig = false;
                if let Some(ti) = SampleUnpacker::emit_samples(
                    &samples,
                    is_trig,
                    &mut self.timeline,
                    &mut self.buf,
                ) && self.trigger_index.is_none()
                {
                    self.trigger_index = Some(ti);
                }
                self.prev_bytes = Some(sample_bytes);
                self.prev_samples = Some(samples);
                continue;
            }

            if b0 == BYTE_TOK_FULL || b0 == BYTE_TOK_KEYFRAME {
                if self.queue.len() < 1 + self.active_bytes {
                    break;
                }
                self.queue.pop_front();
                let mut sample_bytes = Vec::with_capacity(self.active_bytes);
                for _ in 0..self.active_bytes {
                    sample_bytes.push(self.queue.pop_front().unwrap());
                }
                let samples = self.unpacker.unpack_bytes(&sample_bytes);
                let is_trig = self.next_is_trig;
                self.next_is_trig = false;
                if let Some(ti) = SampleUnpacker::emit_samples(
                    &samples,
                    is_trig,
                    &mut self.timeline,
                    &mut self.buf,
                ) && self.trigger_index.is_none()
                {
                    self.trigger_index = Some(ti);
                }
                self.prev_bytes = Some(sample_bytes);
                self.prev_samples = Some(samples);
                continue;
            }

            if b0 == BYTE_TOK_KEYFRAME_PREV {
                if self.queue.len() < 1 + self.active_bytes {
                    break;
                }
                self.queue.pop_front();
                let mut prev_bytes = Vec::with_capacity(self.active_bytes);
                for _ in 0..self.active_bytes {
                    prev_bytes.push(self.queue.pop_front().unwrap());
                }
                let prev_samples = self.unpacker.unpack_bytes(&prev_bytes);
                self.prev_bytes = Some(prev_bytes);
                self.prev_samples = Some(prev_samples);
                continue;
            }

            // Unknown/corrupt byte: skip 1 byte to resync
            self.queue.pop_front();
            self.next_is_trig = false;
        }
    }

    fn decode_batch_paged(
        info: &CoreInfo,
        enable_mask: &[bool],
        stream_words: &[u32],
        status: &CoreStatus,
    ) -> Result<DecodedCapture> {
        let mut dec = Self::new(info, enable_mask, None)?;
        let ram_bytes = usize::from(info.ram_width) / 8;
        let page_words = usize::from(info.page_words);
        if ram_bytes == 0 || !usize::from(info.ram_width).is_multiple_of(32) || page_words == 0 {
            return Err(InterfaceError::InvalidArgument(
                "invalid paged byte-stream geometry".into(),
            ));
        }

        let words_per_entry = ram_bytes / 4;
        let total_entries = stream_words.len() / words_per_entry;
        let skip_entries = if status.wrapped {
            (page_words - (usize::from(status.write_ptr) % page_words)) % page_words
        } else {
            0
        };
        let valid_entries = if status.wrapped {
            total_entries
        } else if status.write_ptr > 0 {
            usize::from(status.write_ptr).min(total_entries)
        } else {
            total_entries
        };

        let start_word = (skip_entries * words_per_entry).min(valid_entries * words_per_entry);
        let end_word = valid_entries * words_per_entry;
        let page_u32s = page_words * words_per_entry;

        let mut cursor = start_word;
        while cursor < end_word {
            let page_end = (cursor + page_u32s).min(end_word);
            dec.queue.clear();
            dec.next_is_trig = false;
            dec.push_words(&stream_words[cursor..page_end]);
            cursor = page_end;
        }

        Ok(dec.snapshot(status))
    }

    fn decode_batch_raw_byte_exact(
        info: &CoreInfo,
        enable_mask: &[bool],
        stream_words: &[u32],
        status: &CoreStatus,
    ) -> Result<DecodedCapture> {
        let unpacker = SampleUnpacker::from_info(info, enable_mask)?;
        let active_bytes = match &unpacker {
            SampleUnpacker::ByteExact { active_indices, .. } => active_indices.len().div_ceil(8),
            _ => usize::from(info.capture_width).div_ceil(8).max(1),
        };
        let ram_bytes = usize::from(info.ram_width) / 8;
        if ram_bytes == 0 || !usize::from(info.ram_width).is_multiple_of(32) {
            return Err(InterfaceError::InvalidArgument(
                "invalid raw byte-exact geometry".into(),
            ));
        }

        let words_per_entry = ram_bytes / 4;
        let total_entries = stream_words.len() / words_per_entry;
        let valid_entries = if status.wrapped {
            total_entries
        } else if status.write_ptr > 0 {
            usize::from(status.write_ptr).min(total_entries)
        } else {
            total_entries
        };

        let mut raw_bytes = Vec::with_capacity(valid_entries * ram_bytes);
        for &w in &stream_words[..valid_entries * words_per_entry] {
            raw_bytes.extend_from_slice(&w.to_le_bytes());
        }

        let first_entry = status.sample_count.saturating_sub(valid_entries as u64);
        let skip_bytes = if status.wrapped {
            let rem =
                ((first_entry.saturating_mul(ram_bytes as u64)) % active_bytes as u64) as usize;
            (active_bytes - rem) % active_bytes
        } else {
            0
        };

        let trig_sample_word = resolve_trigger_entry(status, valid_entries).map(|rel_entry| {
            let trig_byte_start = rel_entry * ram_bytes;
            trig_byte_start.saturating_sub(skip_bytes) / active_bytes
        });

        let lanes = unpacker.lanes() as u64;
        let first_sample_word = if status.wrapped {
            (first_entry
                .saturating_mul(ram_bytes as u64)
                .saturating_add(skip_bytes as u64))
                / active_bytes as u64
        } else {
            0
        };

        let mut buf = SparseSampleBuffer::new(None);
        let mut timeline = GapTimeline::new(first_sample_word.saturating_mul(lanes));
        let mut trigger_index = None;

        if skip_bytes < raw_bytes.len() {
            for (idx, chunk) in raw_bytes[skip_bytes..]
                .chunks_exact(active_bytes)
                .enumerate()
            {
                let samples = unpacker.unpack_bytes(chunk);
                let is_trig = trig_sample_word == Some(idx);
                if let Some(ti) =
                    SampleUnpacker::emit_samples(&samples, is_trig, &mut timeline, &mut buf)
                {
                    trigger_index = Some(ti);
                }
            }
        }

        Ok(DecodedCapture {
            probe_width: unpacker.probe_width(),
            samples: buf.snapshot_samples(),
            trigger_index,
            total_samples: buf.cycle_count().max(timeline.wall_cycle),
            wrapped: status.wrapped,
            dropped_cycles: u64::from(status.dropped_cycles),
            overflow_gaps: Vec::new(),
        })
    }

    fn snapshot(&self, status: &CoreStatus) -> DecodedCapture {
        let samples = self.buf.snapshot_samples();
        let overflow_gaps = self
            .timeline
            .snapshot_gaps(samples.first().map(|s| s.cycle));
        DecodedCapture {
            probe_width: self.unpacker.probe_width(),
            samples,
            trigger_index: self.trigger_index,
            total_samples: self.buf.cycle_count().max(self.timeline.wall_cycle),
            wrapped: status.wrapped,
            dropped_cycles: self
                .timeline
                .resolved_dropped_total
                .max(u64::from(status.dropped_cycles)),
            overflow_gaps,
        }
    }
}

/// Decodes a completed triggered capture across all 9 orthogonal `(FlexibleBufferMode, DebugRleMode)`
/// combinations, dispatching purely on `info.capabilities`.
pub fn decode_capture_sparse(
    info: &CoreInfo,
    enable_mask: &[bool],
    raw_words: &[u32],
    status: &CoreStatus,
) -> Result<DecodedCapture> {
    if info.has_cap(CAP_RLE_WORD) {
        let mut dec = WordRleDecoder::new(info, enable_mask, None)?;
        dec.push_words(raw_words);
        Ok(dec.snapshot(status))
    } else if info.has_cap(CAP_RLE_BYTE_STREAM) {
        ByteStreamDecoder::decode_batch_paged(info, enable_mask, raw_words, status)
    } else if info.has_cap(CAP_FLEX_BYTE) {
        ByteStreamDecoder::decode_batch_raw_byte_exact(info, enable_mask, raw_words, status)
    } else {
        RawWordDecoder::decode_batch(info, enable_mask, raw_words, status)
    }
}

enum StreamingDecoderState {
    RawWords(RawWordDecoder),
    WordRle(WordRleDecoder),
    ByteStream(ByteStreamDecoder),
}

/// Incremental, bounded-memory sparse decoder for real-time hardware debugger
/// streaming across all 9 `(FlexibleBufferMode, DebugRleMode)` combinations.
///
/// Consumes 32-bit transport stream words incrementally without losing packet or
/// byte-token alignment, tracks RLE runs in O(1), aligns resumed samples across
/// hardware streaming overflow gaps, and keeps transition memory bounded via a
/// rolling window.
pub struct StreamingCaptureDecoder {
    state: StreamingDecoderState,
    drained_incremental: bool,
}

impl StreamingCaptureDecoder {
    pub fn new(info: &CoreInfo, enable_mask: &[bool], max_transitions: usize) -> Result<Self> {
        let cap = Some(max_transitions.max(1));
        let state = if info.has_cap(CAP_RLE_WORD) {
            StreamingDecoderState::WordRle(WordRleDecoder::new(info, enable_mask, cap)?)
        } else if info.has_cap(CAP_RLE_BYTE_STREAM) || info.has_cap(CAP_FLEX_BYTE) {
            StreamingDecoderState::ByteStream(ByteStreamDecoder::new(info, enable_mask, cap)?)
        } else {
            StreamingDecoderState::RawWords(RawWordDecoder::new(info, enable_mask, cap)?)
        };
        Ok(Self {
            state,
            drained_incremental: false,
        })
    }

    fn timeline_mut(&mut self) -> &mut GapTimeline {
        match &mut self.state {
            StreamingDecoderState::RawWords(dec) => &mut dec.timeline,
            StreamingDecoderState::WordRle(dec) => &mut dec.timeline,
            StreamingDecoderState::ByteStream(dec) => &mut dec.timeline,
        }
    }

    fn timeline(&self) -> &GapTimeline {
        match &self.state {
            StreamingDecoderState::RawWords(dec) => &dec.timeline,
            StreamingDecoderState::WordRle(dec) => &dec.timeline,
            StreamingDecoderState::ByteStream(dec) => &dec.timeline,
        }
    }

    /// Registers raw streaming overflow gap records popped from `dbg_mem_ctrl`'s gap
    /// queue (`DebugClient::drain_gap_events`).
    ///
    /// Must be called **before** feeding the stream words that followed those gaps via
    /// [`Self::push_words`] so resumed samples are placed at their exact wall-clock cycles.
    pub fn push_gap_events(&mut self, records: &[RawGapRecord]) {
        if records.is_empty() {
            return;
        }
        let tl = self.timeline_mut();
        tl.push_raw_records(records);
        tl.flush_due_gaps();
    }

    /// Feeds newly received 32-bit transport stream words into the incremental decoder.
    pub fn push_words(&mut self, words: &[u32]) {
        if words.is_empty() {
            return;
        }
        match &mut self.state {
            StreamingDecoderState::RawWords(dec) => dec.push_words(words),
            StreamingDecoderState::WordRle(dec) => dec.push_words(words),
            StreamingDecoderState::ByteStream(dec) => dec.push_words(words),
        }
    }

    /// Returns `true` if at least one sample has been decoded.
    pub fn has_samples(&self) -> bool {
        match &self.state {
            StreamingDecoderState::RawWords(dec) => dec.buf.last_sample.is_some(),
            StreamingDecoderState::WordRle(dec) => dec.buf.last_sample.is_some(),
            StreamingDecoderState::ByteStream(dec) => dec.buf.last_sample.is_some(),
        }
    }

    /// Returns the total wall-clock capture cycles spanned so far (including applied gaps).
    pub fn committed_cycles(&self) -> u64 {
        self.timeline().wall_cycle
    }

    /// Returns the cumulative dropped cycles across all resolved overflow gaps so far.
    pub fn resolved_dropped_cycles(&self) -> u64 {
        self.timeline().resolved_dropped_total
    }

    /// Drains newly committed sparse samples since the previous drain into `out`
    /// without cloning history, keeping the latest sample state intact for RLE
    /// deduplication. Returns the latest committed cycle index (including any
    /// O(1) RLE repeat advance) if at least one sample has been committed.
    ///
    /// **Note:** Mutually exclusive with [`Self::snapshot`], which expects the
    /// full committed history to remain inside the decoder's internal buffer.
    pub fn drain_incremental(&mut self, out: &mut Vec<DecodedSample>) -> Option<u64> {
        self.drained_incremental = true;
        self.timeline_mut().incremental_mode = true;
        let buf = match &mut self.state {
            StreamingDecoderState::RawWords(dec) => &mut dec.buf,
            StreamingDecoderState::WordRle(dec) => &mut dec.buf,
            StreamingDecoderState::ByteStream(dec) => &mut dec.buf,
        };
        out.extend(buf.samples.drain(..));
        buf.last_sample.as_ref().map(|s| s.cycle)
    }

    /// Drains any newly resolved streaming overflow gaps since the previous drain.
    ///
    /// **Note:** Mutually exclusive with [`Self::snapshot`].
    pub fn drain_incremental_gaps(&mut self, out: &mut Vec<DecodedOverflowGap>) {
        self.drained_incremental = true;
        let tl = self.timeline_mut();
        tl.incremental_mode = true;
        out.extend(tl.resolved.drain(..));
    }

    /// Protocol v2 decoders commit byte tokens incrementally as words arrive, so
    /// no buffered partial page requires separate lookahead.
    pub fn peek_partial_page(&self) -> (Vec<DecodedSample>, Option<u64>) {
        (Vec::new(), None)
    }

    /// Produces a sparse [`DecodedCapture`] snapshot for UI rendering.
    ///
    /// **Note:** Mutually exclusive with [`Self::drain_incremental`]; once samples
    /// have been drained incrementally, the decoder no longer retains prior history.
    pub fn snapshot(&self, status: &CoreStatus) -> DecodedCapture {
        debug_assert!(
            !self.drained_incremental,
            "StreamingCaptureDecoder::snapshot() must not be called after drain_incremental()"
        );
        match &self.state {
            StreamingDecoderState::RawWords(dec) => dec.snapshot(status),
            StreamingDecoderState::WordRle(dec) => dec.snapshot(status),
            StreamingDecoderState::ByteStream(dec) => dec.snapshot(status),
        }
    }
}
