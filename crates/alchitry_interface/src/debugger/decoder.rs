//! Sample decoders and host-side butterfly compactor routing solver for the
//! Alchitry in-chip hardware debugger.

use std::collections::VecDeque;

use crate::error::{InterfaceError, Result};

use super::protocol::{
    CAP_BIT_EXACT, CAP_COMPACTOR, CAP_POW2_PACK, CoreInfo, CoreStatus, DebugProfile,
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

/// Decoded capture trace ready for waveform conversion or CLI inspection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedCapture {
    pub probe_width: usize,
    pub samples: Vec<DecodedSample>,
    /// Index into `samples` where the trigger fired (if present inside the retained buffer).
    pub trigger_index: Option<usize>,
    pub total_samples: u64,
    pub wrapped: bool,
    pub dropped_cycles: u32,
}

impl DecodedCapture {
    /// Returns the number of captured sample cycles spanned by `self.samples`.
    /// Works identically for dense per-cycle captures and sparse change-only captures.
    pub fn captured_cycle_count(&self) -> u64 {
        match (self.samples.first(), self.samples.last()) {
            (Some(first), Some(last)) => last.cycle.saturating_sub(first.cycle).saturating_add(1),
            _ => 0,
        }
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

    fn clear(&mut self) {
        self.samples.clear();
        self.last_sample = None;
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

trait BitSource {
    fn remaining(&self) -> usize;
    fn read_bit(&mut self) -> Option<bool>;

    fn read_u64(&mut self, n: usize) -> Option<u64> {
        if n > 64 || self.remaining() < n {
            return None;
        }
        let mut val = 0u64;
        for i in 0..n {
            if self.read_bit()? {
                val |= 1u64 << i;
            }
        }
        Some(val)
    }

    fn read_bits_vec(&mut self, n: usize) -> Option<Vec<u32>> {
        if self.remaining() < n {
            return None;
        }
        let limbs = n.div_ceil(32).max(1);
        let mut out = vec![0u32; limbs];
        for i in 0..n {
            if self.read_bit()? {
                out[i / 32] |= 1u32 << (i % 32);
            }
        }
        Some(out)
    }
}

/// LSB-first streaming bit queue that discards consumed `u32` words in O(1).
#[derive(Clone, Debug, Default)]
struct BitQueue {
    words: VecDeque<u32>,
    head_bit: usize,
}

impl BitQueue {
    fn push_words(&mut self, slice: &[u32]) {
        self.words.extend(slice.iter().copied());
    }

    fn available_bits(&self) -> usize {
        (self.words.len() * 32).saturating_sub(self.head_bit)
    }

    fn bit_at(&self, offset: usize) -> Option<bool> {
        let abs = self.head_bit.checked_add(offset)?;
        let word = *self.words.get(abs / 32)?;
        Some(((word >> (abs % 32)) & 1) != 0)
    }

    fn consume_bits(&mut self, count: usize) {
        let count = count.min(self.available_bits());
        let new_head = self.head_bit + count;
        let drop_words = new_head / 32;
        for _ in 0..drop_words {
            self.words.pop_front();
        }
        self.head_bit = new_head % 32;
    }

    fn reader(&self, bit_limit: usize) -> BitQueueReader<'_> {
        BitQueueReader {
            queue: self,
            offset: 0,
            limit: bit_limit.min(self.available_bits()),
        }
    }
}

struct BitQueueReader<'a> {
    queue: &'a BitQueue,
    offset: usize,
    limit: usize,
}

impl BitSource for BitQueueReader<'_> {
    fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.offset)
    }

    fn read_bit(&mut self) -> Option<bool> {
        if self.offset >= self.limit {
            return None;
        }
        let bit = self.queue.bit_at(self.offset)?;
        self.offset += 1;
        Some(bit)
    }
}

/// Decodes a `Simple` (fixed-width raw) capture stream into per-cycle samples,
/// restoring exact cycle numbers and relative trigger position even after circular wrap.
pub fn decode_simple_raw(
    probe_width: usize,
    raw_words: &[u32],
    status: &CoreStatus,
) -> Result<DecodedCapture> {
    if probe_width == 0 {
        return Err(InterfaceError::InvalidArgument(
            "probe_width must be at least 1".into(),
        ));
    }
    let words_per_entry = probe_width.div_ceil(32);
    if !raw_words.len().is_multiple_of(words_per_entry) {
        return Err(InterfaceError::InvalidArgument(format!(
            "raw stream word count ({}) is not a multiple of words_per_entry ({words_per_entry})",
            raw_words.len()
        )));
    }

    let sample_count = raw_words.len() / words_per_entry;
    let first_cycle = status.sample_count.saturating_sub(sample_count as u64);
    let last_word_mask = if probe_width.is_multiple_of(32) {
        u32::MAX
    } else {
        (1u32 << (probe_width % 32)) - 1
    };

    let mut samples = Vec::with_capacity(sample_count);
    for (idx, chunk) in raw_words.chunks_exact(words_per_entry).enumerate() {
        let mut words = chunk.to_vec();
        if let Some(last) = words.last_mut() {
            *last &= last_word_mask;
        }
        samples.push(DecodedSample {
            cycle: first_cycle + idx as u64,
            words,
        });
    }

    // Reconstruct the trigger sample index relative to the retained window (only valid in Done state)
    let trig_cycle_low = u64::from(status.trigger_pos);
    let trigger_index = if sample_count == 0 || status.state != super::protocol::CaptureState::Done
    {
        None
    } else {
        let base_hi = status.sample_count & !0xFFFF_FFFFu64;
        let mut trig_cycle = base_hi | trig_cycle_low;
        if trig_cycle > status.sample_count {
            trig_cycle = trig_cycle.saturating_sub(1u64 << 32);
        }
        if trig_cycle >= first_cycle && trig_cycle < first_cycle + sample_count as u64 {
            Some((trig_cycle - first_cycle) as usize)
        } else {
            None
        }
    };

    Ok(DecodedCapture {
        probe_width,
        samples,
        trigger_index,
        total_samples: status.sample_count,
        wrapped: status.wrapped,
        dropped_cycles: status.dropped_cycles,
    })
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
    // Track each active bit's (current_wire, remaining_shift_distance)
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

/// Encodes combined trigger + butterfly compactor serial config bytes for
/// `dbg_core_balanced.luc` (daisy-chained: host -> compactor -> trigger_basic).
pub fn encode_balanced_config(
    rules: &[super::protocol::TriggerRule],
    enable_mask: &[bool],
    capture_width: usize,
) -> Result<Vec<u8>> {
    if rules.len() != enable_mask.len() {
        return Err(InterfaceError::InvalidArgument(format!(
            "trigger rule count ({}) must match enable_mask length ({})",
            rules.len(),
            enable_mask.len()
        )));
    }
    let comp_bits = compute_compactor_routing(enable_mask, capture_width)?;
    let mut bits = Vec::with_capacity(rules.len() * 3 + comp_bits.len());
    // Trigger bits shifted first so they pass through compactor into trig_cfg
    for rule in rules {
        let code = rule.code();
        bits.push((code & 1) != 0);
        bits.push((code & 2) != 0);
        bits.push((code & 4) != 0);
    }
    bits.extend(comp_bits);
    Ok(super::protocol::pack_serial_config_bits(&bits))
}

/// Computes `(k_active, log2_k_pow2)` for `REG_PACK_CFG` in Balanced mode.
pub fn balanced_pack_params(enable_mask: &[bool]) -> Result<(u16, u8)> {
    let w = enable_mask.len();
    if w == 0 || !w.is_power_of_two() {
        return Err(InterfaceError::InvalidArgument(format!(
            "Balanced probe width ({w}) must be a power of 2"
        )));
    }
    let k = enable_mask.iter().filter(|&&b| b).count();
    if k == 0 {
        return Err(InterfaceError::InvalidArgument(
            "at least one signal must be enabled for capture".into(),
        ));
    }
    let k_pow2 = k.next_power_of_two().min(w);
    let log2_k = k_pow2.trailing_zeros() as u8;
    Ok((k as u16, log2_k))
}

/// Decodes a `Balanced` (`dbg_core_balanced` + `dbg_rle_coalescer`) 32-bit packet
/// stream into unpacked per-cycle samples with original probe bit positions restored.
pub fn decode_balanced_stream(
    probe_width: usize,
    enable_mask: &[bool],
    stream_words: &[u32],
    status: &CoreStatus,
) -> Result<DecodedCapture> {
    if probe_width == 0 || !probe_width.is_power_of_two() || enable_mask.len() != probe_width {
        return Err(InterfaceError::InvalidArgument(format!(
            "invalid Balanced probe_width ({probe_width}) / enable_mask ({})",
            enable_mask.len()
        )));
    }
    let active_indices: Vec<usize> = enable_mask
        .iter()
        .enumerate()
        .filter_map(|(i, &en)| en.then_some(i))
        .collect();
    if active_indices.is_empty() {
        return Err(InterfaceError::InvalidArgument(
            "enable_mask must enable at least one signal".into(),
        ));
    }

    let k_pow2 = active_indices.len().next_power_of_two().min(probe_width);
    let samples_per_word = probe_width / k_pow2;
    let inline_single = probe_width <= 24;
    let extra_words = if inline_single {
        0
    } else {
        probe_width.div_ceil(32)
    };
    let sample_limbs = probe_width.div_ceil(32);

    let mut unpacked_words: Vec<Vec<u32>> = Vec::new();
    let mut prev_word: Option<Vec<u32>> = None;
    let mut idx = 0usize;

    while idx < stream_words.len() {
        let hdr = stream_words[idx];
        idx += 1;

        if (hdr & 0x8000_0000) != 0 {
            // RLE_LONG packet: repeat previous packed word `count` times
            let count = (hdr & 0x7FFF_FFFF) as usize;
            if let Some(ref prev) = prev_word {
                for _ in 0..count {
                    unpacked_words.push(prev.clone());
                }
            }
        } else {
            // DATA packet: optional preceding inline run + packed word
            let inline_run = ((hdr >> 24) & 0x7F) as usize;
            if inline_run > 0
                && let Some(ref prev) = prev_word
            {
                for _ in 0..inline_run {
                    unpacked_words.push(prev.clone());
                }
            }

            let word_bits = if inline_single {
                vec![hdr & 0x00FF_FFFF]
            } else {
                if idx + extra_words > stream_words.len() {
                    break;
                }
                let slice = stream_words[idx..idx + extra_words].to_vec();
                idx += extra_words;
                slice
            };
            unpacked_words.push(word_bits.clone());
            prev_word = Some(word_bits);
        }
    }

    // Expand each packed word into `samples_per_word` scattered samples
    let mut samples = Vec::with_capacity(unpacked_words.len() * samples_per_word);
    for (w_idx, packed_word) in unpacked_words.iter().enumerate() {
        for lane in 0..samples_per_word {
            let base_bit = lane * k_pow2;
            let mut scattered = vec![0u32; sample_limbs];
            for (k_i, &orig_bit) in active_indices.iter().enumerate() {
                let src_bit = base_bit + k_i;
                let bit_val = (packed_word[src_bit / 32] >> (src_bit % 32)) & 1;
                if bit_val != 0 {
                    scattered[orig_bit / 32] |= 1u32 << (orig_bit % 32);
                }
            }
            samples.push(DecodedSample {
                cycle: (w_idx * samples_per_word + lane) as u64,
                words: scattered,
            });
        }
    }

    Ok(DecodedCapture {
        probe_width,
        samples,
        trigger_index: None,
        total_samples: status.sample_count,
        wrapped: status.wrapped,
        dropped_cycles: status.dropped_cycles,
    })
}

/// Encodes combined multi-term trigger (`qual`, `term1`, `term0`) + butterfly
/// compactor routing config bytes for `dbg_core_full.luc`.
pub fn encode_full_config(
    term0_rules: &[super::protocol::TriggerRule],
    term1_rules: &[super::protocol::TriggerRule],
    qual_rules: &[super::protocol::TriggerRule],
    enable_mask: &[bool],
    capture_width: usize,
) -> Result<Vec<u8>> {
    let w = enable_mask.len();
    if term0_rules.len() != w || term1_rules.len() != w || qual_rules.len() != w {
        return Err(InterfaceError::InvalidArgument(
            "term0, term1, qual, and enable_mask must all have length PROBE_WIDTH".into(),
        ));
    }
    let comp_bits = compute_compactor_routing(enable_mask, capture_width)?;
    let mut bits = Vec::with_capacity(w * 9 + comp_bits.len());
    // Daisy chain: host -> compactor -> trigger_adv (cfg[LSB..MSB] = qual, term1, term0)
    for group in [qual_rules, term1_rules, term0_rules] {
        for rule in group {
            let code = rule.code();
            bits.push((code & 1) != 0);
            bits.push((code & 2) != 0);
            bits.push((code & 4) != 0);
        }
    }
    bits.extend(comp_bits);
    Ok(super::protocol::pack_serial_config_bits(&bits))
}

struct BitReader<'a> {
    words: &'a [u32],
    bit_pos: usize,
    bit_limit: usize,
}

impl<'a> BitReader<'a> {
    fn new(words: &'a [u32], bit_limit: usize) -> Self {
        Self {
            words,
            bit_pos: 0,
            bit_limit: bit_limit.min(words.len() * 32),
        }
    }

    fn remaining(&self) -> usize {
        self.bit_limit.saturating_sub(self.bit_pos)
    }

    fn read_bit(&mut self) -> Option<bool> {
        if self.bit_pos >= self.bit_limit {
            return None;
        }
        let w = self.words[self.bit_pos / 32];
        let b = ((w >> (self.bit_pos % 32)) & 1) != 0;
        self.bit_pos += 1;
        Some(b)
    }

    fn read_u64(&mut self, n: usize) -> Option<u64> {
        if n > 64 || self.remaining() < n {
            return None;
        }
        let mut val = 0u64;
        for i in 0..n {
            if self.read_bit()? {
                val |= 1u64 << i;
            }
        }
        Some(val)
    }

    fn read_bits_vec(&mut self, n: usize) -> Option<Vec<u32>> {
        if self.remaining() < n {
            return None;
        }
        let limbs = n.div_ceil(32).max(1);
        let mut out = vec![0u32; limbs];
        for i in 0..n {
            if self.read_bit()? {
                out[i / 32] |= 1u32 << (i % 32);
            }
        }
        Some(out)
    }
}

impl BitSource for BitReader<'_> {
    fn remaining(&self) -> usize {
        self.bit_limit.saturating_sub(self.bit_pos)
    }

    fn read_bit(&mut self) -> Option<bool> {
        if self.bit_pos >= self.bit_limit {
            return None;
        }
        let w = self.words[self.bit_pos / 32];
        let b = ((w >> (self.bit_pos % 32)) & 1) != 0;
        self.bit_pos += 1;
        Some(b)
    }
}

fn scatter_compacted_words(
    probe_width: usize,
    active_indices: &[usize],
    compacted: &[u32],
) -> Vec<u32> {
    let limbs = probe_width.div_ceil(32).max(1);
    let mut scattered = vec![0u32; limbs];
    for (k_i, &orig_bit) in active_indices.iter().enumerate() {
        let bit_val = (compacted[k_i / 32] >> (k_i % 32)) & 1;
        if bit_val != 0 {
            scattered[orig_bit / 32] |= 1u32 << (orig_bit % 32);
        }
    }
    scattered
}

fn scatter_compacted_sample(
    probe_width: usize,
    active_indices: &[usize],
    compacted: &[u32],
    cycle: u64,
) -> DecodedSample {
    DecodedSample {
        cycle,
        words: scatter_compacted_words(probe_width, active_indices, compacted),
    }
}

/// Decodes a `Full` profile **bit-exact raw** capture stream (`raw_bypass = 1`),
/// unpacking contiguous `K`-bit samples tightly across `RAM_WIDTH`-bit BRAM words.
pub fn decode_full_raw_bitstream(
    probe_width: usize,
    enable_mask: &[bool],
    total_valid_bits: usize,
    stream_words: &[u32],
    status: &CoreStatus,
) -> Result<DecodedCapture> {
    if probe_width == 0 || enable_mask.len() != probe_width {
        return Err(InterfaceError::InvalidArgument(
            "enable_mask length must equal probe_width".into(),
        ));
    }
    let active_indices: Vec<usize> = enable_mask
        .iter()
        .enumerate()
        .filter_map(|(i, &en)| en.then_some(i))
        .collect();
    let k = active_indices.len();
    if k == 0 {
        return Err(InterfaceError::InvalidArgument(
            "enable_mask must enable at least one signal".into(),
        ));
    }

    let mut reader = BitReader::new(stream_words, total_valid_bits);
    let mut samples = Vec::with_capacity(reader.remaining() / k);
    let mut cycle = 0u64;
    while let Some(compacted) = reader.read_bits_vec(k) {
        samples.push(scatter_compacted_sample(
            probe_width,
            &active_indices,
            &compacted,
            cycle,
        ));
        cycle += 1;
    }

    Ok(DecodedCapture {
        probe_width,
        samples,
        trigger_index: None,
        total_samples: status.sample_count,
        wrapped: status.wrapped,
        dropped_cycles: status.dropped_cycles,
    })
}

/// Decodes a `Full` profile **paged bitstream RLE / Sparse-Byte Delta** stream
/// (`raw_bypass = 0`), respecting self-contained `PAGE_WORDS * RAM_WIDTH`-bit
/// pages, partial trailing pages, circular wrap alignment, and all-1s EOP padding.
pub fn decode_full_paged_bitstream(
    probe_width: usize,
    ram_width: usize,
    page_words: usize,
    enable_mask: &[bool],
    stream_words: &[u32],
    status: &CoreStatus,
) -> Result<DecodedCapture> {
    if probe_width == 0 || enable_mask.len() != probe_width || ram_width == 0 || page_words == 0 {
        return Err(InterfaceError::InvalidArgument(
            "invalid Full paged decode parameters".into(),
        ));
    }
    let active_indices: Vec<usize> = enable_mask
        .iter()
        .enumerate()
        .filter_map(|(i, &en)| en.then_some(i))
        .collect();
    let k = active_indices.len();
    if k == 0 || k > 128 {
        return Err(InterfaceError::InvalidArgument(
            "Full paged decode requires 1..=128 enabled bits".into(),
        ));
    }
    let active_bytes = k.div_ceil(8);
    let page_bits = page_words * ram_width;
    let max_stream_bits = stream_words.len() * 32;

    // Determine valid bit range and first page-aligned Keyframe boundary:
    // - After circular wrap with write_ptr % page_words != 0, readout begins at write_ptr
    //   inside an overwritten page; skip the headless fragment `(page_words - write_ptr % page_words) % page_words`
    //   to land directly on the oldest intact page Keyframe.
    // - For non-wrapped captures with write_ptr > 0, clamp valid bits to `write_ptr * ram_width`
    //   (plus any unflushed partial bits reported in `last_fill` if already flushed) so gearbox
    //   32-bit zero padding past the last BRAM entry is not misread as `0 + K` raw tokens.
    let (first_page_bit, total_bits) = if status.wrapped {
        let skip_entries = (page_words - (usize::from(status.write_ptr) % page_words)) % page_words;
        let total_entries = max_stream_bits / ram_width;
        (
            (skip_entries * ram_width).min(max_stream_bits),
            (total_entries * ram_width).min(max_stream_bits),
        )
    } else if status.write_ptr > 0 {
        (
            0usize,
            (usize::from(status.write_ptr) * ram_width).min(max_stream_bits),
        )
    } else {
        (0usize, max_stream_bits)
    };

    let mut samples = Vec::new();
    let mut cycle = 0u64;
    let mut prev: Option<Vec<u32>> = None;

    let mut start_bit = first_page_bit;
    while start_bit < total_bits {
        let end_bit = (start_bit + page_bits).min(total_bits);
        let mut reader = BitReader {
            words: stream_words,
            bit_pos: start_bit,
            bit_limit: end_bit,
        };
        start_bit = end_bit;

        'page: while reader.remaining() > 0 {
            let Some(b0) = reader.read_bit() else {
                break;
            };
            if !b0 {
                // 0 + K-bit raw sample
                let Some(compacted) = reader.read_bits_vec(k) else {
                    break;
                };
                samples.push(scatter_compacted_sample(
                    probe_width,
                    &active_indices,
                    &compacted,
                    cycle,
                ));
                cycle += 1;
                prev = Some(compacted);
            } else {
                // Starts with 1
                let Some(b1) = reader.read_bit() else {
                    break; // 1-padded page tail
                };
                if !b1 {
                    // 10 + 4b short RLE (1..16 repeats of prev)
                    let Some(r_m1) = reader.read_u64(4) else {
                        break;
                    };
                    if let Some(ref last) = prev {
                        for _ in 0..=(r_m1 as usize) {
                            samples.push(scatter_compacted_sample(
                                probe_width,
                                &active_indices,
                                last,
                                cycle,
                            ));
                            cycle += 1;
                        }
                    }
                } else {
                    let Some(b2) = reader.read_bit() else {
                        break;
                    };
                    if !b2 {
                        // 110 + 12b long RLE (1..4096 repeats of prev)
                        let Some(r_m1) = reader.read_u64(12) else {
                            break;
                        };
                        if let Some(ref last) = prev {
                            for _ in 0..=(r_m1 as usize) {
                                samples.push(scatter_compacted_sample(
                                    probe_width,
                                    &active_indices,
                                    last,
                                    cycle,
                                ));
                                cycle += 1;
                            }
                        }
                    } else {
                        let Some(b3) = reader.read_bit() else {
                            break;
                        };
                        if b3 {
                            // 1111 = EOP sentinel: advance cleanly to next page
                            break;
                        }
                        let Some(b4) = reader.read_bit() else {
                            break;
                        };
                        if !b4 {
                            // 11100 + 15b seq + K-bit baseline Keyframe
                            let Some(_seq) = reader.read_u64(15) else {
                                break;
                            };
                            let Some(compacted) = reader.read_bits_vec(k) else {
                                break;
                            };
                            samples.push(scatter_compacted_sample(
                                probe_width,
                                &active_indices,
                                &compacted,
                                cycle,
                            ));
                            cycle += 1;
                            prev = Some(compacted);
                        } else {
                            // 11101 + active_bytes mask + changed bytes (Sparse-Byte Delta)
                            let Some(byte_mask) = reader.read_u64(active_bytes) else {
                                break;
                            };
                            let mut cur = prev
                                .clone()
                                .unwrap_or_else(|| vec![0u32; k.div_ceil(32).max(1)]);
                            for byte_i in 0..active_bytes {
                                if ((byte_mask >> byte_i) & 1) != 0 {
                                    let Some(bval) = reader.read_u64(8) else {
                                        break 'page;
                                    };
                                    let limb = (byte_i * 8) / 32;
                                    let shift = (byte_i * 8) % 32;
                                    cur[limb] = (cur[limb] & !(0xFFu32 << shift))
                                        | ((bval as u32) << shift);
                                }
                            }
                            samples.push(scatter_compacted_sample(
                                probe_width,
                                &active_indices,
                                &cur,
                                cycle,
                            ));
                            cycle += 1;
                            prev = Some(cur);
                        }
                    }
                }
            }
        }
    }

    Ok(DecodedCapture {
        probe_width,
        samples,
        trigger_index: None,
        total_samples: status.sample_count,
        wrapped: status.wrapped,
        dropped_cycles: status.dropped_cycles,
    })
}

/// Decodes a `Simple` (fixed-width raw) capture stream into a sparse change-only
/// [`DecodedCapture`] while preserving the exact cycle span and trigger index.
pub fn decode_simple_raw_sparse(
    probe_width: usize,
    raw_words: &[u32],
    status: &CoreStatus,
) -> Result<DecodedCapture> {
    if probe_width == 0 {
        return Err(InterfaceError::InvalidArgument(
            "probe_width must be at least 1".into(),
        ));
    }
    let words_per_entry = probe_width.div_ceil(32);
    if !raw_words.len().is_multiple_of(words_per_entry) {
        return Err(InterfaceError::InvalidArgument(format!(
            "raw stream word count ({}) is not a multiple of words_per_entry ({words_per_entry})",
            raw_words.len()
        )));
    }

    let sample_count = raw_words.len() / words_per_entry;
    let first_cycle = status.sample_count.saturating_sub(sample_count as u64);
    let last_word_mask = if probe_width.is_multiple_of(32) {
        u32::MAX
    } else {
        (1u32 << (probe_width % 32)) - 1
    };

    let trig_cycle = if sample_count == 0 || status.state != super::protocol::CaptureState::Done {
        None
    } else {
        let base_hi = status.sample_count & !0xFFFF_FFFFu64;
        let mut tc = base_hi | u64::from(status.trigger_pos);
        if tc > status.sample_count {
            tc = tc.saturating_sub(1u64 << 32);
        }
        (tc >= first_cycle && tc < first_cycle + sample_count as u64).then_some(tc)
    };

    let mut buf = SparseSampleBuffer::new(None);
    let mut trigger_index = None;
    for (idx, chunk) in raw_words.chunks_exact(words_per_entry).enumerate() {
        let cycle = first_cycle + idx as u64;
        let mut words = chunk.to_vec();
        if let Some(last) = words.last_mut() {
            *last &= last_word_mask;
        }
        if trig_cycle == Some(cycle) {
            trigger_index = Some(buf.push_forced(cycle, words));
        } else {
            buf.push(cycle, words);
        }
    }

    Ok(DecodedCapture {
        probe_width,
        samples: buf.snapshot_samples(),
        trigger_index,
        total_samples: status.sample_count,
        wrapped: status.wrapped,
        dropped_cycles: status.dropped_cycles,
    })
}

#[derive(Clone, Debug)]
struct BalancedPrevWord {
    lanes: Vec<Vec<u32>>,
    uniform: bool,
    transitions_per_word: usize,
}

#[derive(Clone, Debug)]
struct BalancedSparseDecoder {
    probe_width: usize,
    active_indices: Vec<usize>,
    k_pow2: usize,
    samples_per_word: usize,
    inline_single: bool,
    extra_words: usize,
    sample_limbs: usize,
    pending_words: Vec<u32>,
    prev_word: Option<BalancedPrevWord>,
    cycle: u64,
    buf: SparseSampleBuffer,
}

impl BalancedSparseDecoder {
    fn new(
        probe_width: usize,
        enable_mask: &[bool],
        max_transitions: Option<usize>,
    ) -> Result<Self> {
        if probe_width == 0 || !probe_width.is_power_of_two() || enable_mask.len() != probe_width {
            return Err(InterfaceError::InvalidArgument(format!(
                "invalid Balanced probe_width ({probe_width}) / enable_mask ({})",
                enable_mask.len()
            )));
        }
        let active_indices: Vec<usize> = enable_mask
            .iter()
            .enumerate()
            .filter_map(|(i, &en)| en.then_some(i))
            .collect();
        if active_indices.is_empty() {
            return Err(InterfaceError::InvalidArgument(
                "enable_mask must enable at least one signal".into(),
            ));
        }
        let k_pow2 = active_indices.len().next_power_of_two().min(probe_width);
        let samples_per_word = probe_width / k_pow2;
        let inline_single = probe_width <= 24;
        let extra_words = if inline_single {
            0
        } else {
            probe_width.div_ceil(32)
        };
        let sample_limbs = probe_width.div_ceil(32);

        Ok(Self {
            probe_width,
            active_indices,
            k_pow2,
            samples_per_word,
            inline_single,
            extra_words,
            sample_limbs,
            pending_words: Vec::new(),
            prev_word: None,
            cycle: 0,
            buf: SparseSampleBuffer::new(max_transitions),
        })
    }

    fn unpack_word_lanes(&self, packed_word: &[u32]) -> BalancedPrevWord {
        let mut lanes = Vec::with_capacity(self.samples_per_word);
        for lane in 0..self.samples_per_word {
            let base_bit = lane * self.k_pow2;
            let mut scattered = vec![0u32; self.sample_limbs];
            for (k_i, &orig_bit) in self.active_indices.iter().enumerate() {
                let src_bit = base_bit + k_i;
                let bit_val = (packed_word[src_bit / 32] >> (src_bit % 32)) & 1;
                if bit_val != 0 {
                    scattered[orig_bit / 32] |= 1u32 << (orig_bit % 32);
                }
            }
            lanes.push(scattered);
        }
        let uniform = lanes.windows(2).all(|w| w[0] == w[1]);
        let internal_changes = lanes.windows(2).filter(|w| w[0] != w[1]).count();
        BalancedPrevWord {
            lanes,
            uniform,
            transitions_per_word: internal_changes.saturating_add(1),
        }
    }

    fn emit_word(&mut self, word: &BalancedPrevWord) {
        if word.uniform {
            if let Some(first) = word.lanes.first() {
                self.buf.push(self.cycle, first.clone());
                if self.samples_per_word > 1 {
                    self.buf.advance_repeat((self.samples_per_word - 1) as u64);
                }
            }
            self.cycle = self.cycle.saturating_add(self.samples_per_word as u64);
        } else {
            for lane in &word.lanes {
                self.buf.push(self.cycle, lane.clone());
                self.cycle = self.cycle.saturating_add(1);
            }
        }
    }

    fn emit_repeat(&mut self, count: u64) {
        if count == 0 {
            return;
        }
        let Some(prev) = self.prev_word.clone() else {
            return;
        };
        if prev.uniform {
            let repeat_cycles = count.saturating_mul(self.samples_per_word as u64);
            self.buf.advance_repeat(repeat_cycles);
            self.cycle = self.cycle.saturating_add(repeat_cycles);
            return;
        }

        // Non-uniform multi-lane word repeated `count` times: if capped, skip directly
        // to the trailing repetitions that fit in the rolling transition window.
        let mut reps = count;
        if let Some(cap) = self.buf.max_transitions {
            let max_words = ((cap / prev.transitions_per_word).saturating_add(2)) as u64;
            if reps > max_words {
                let skipped = reps - max_words;
                self.cycle = self
                    .cycle
                    .saturating_add(skipped.saturating_mul(self.samples_per_word as u64));
                self.buf.clear();
                reps = max_words;
            }
        }
        for _ in 0..reps {
            self.emit_word(&prev);
        }
    }

    fn push_words(&mut self, words: &[u32]) {
        if words.is_empty() {
            return;
        }
        let mut combined_storage = Vec::new();
        let slice: &[u32] = if self.pending_words.is_empty() {
            words
        } else {
            combined_storage.reserve(self.pending_words.len() + words.len());
            combined_storage.extend_from_slice(&self.pending_words);
            combined_storage.extend_from_slice(words);
            self.pending_words.clear();
            &combined_storage
        };

        let mut idx = 0usize;
        while idx < slice.len() {
            let hdr = slice[idx];
            if (hdr & 0x8000_0000) != 0 {
                idx += 1;
                let count = u64::from(hdr & 0x7FFF_FFFF);
                self.emit_repeat(count);
            } else if self.inline_single {
                idx += 1;
                let inline_run = u64::from((hdr >> 24) & 0x7F);
                self.emit_repeat(inline_run);
                let packed = [hdr & 0x00FF_FFFF];
                let unpacked = self.unpack_word_lanes(&packed);
                self.emit_word(&unpacked);
                self.prev_word = Some(unpacked);
            } else {
                if idx + 1 + self.extra_words > slice.len() {
                    self.pending_words.extend_from_slice(&slice[idx..]);
                    break;
                }
                let inline_run = u64::from((hdr >> 24) & 0x7F);
                let packed = &slice[idx + 1..idx + 1 + self.extra_words];
                idx += 1 + self.extra_words;
                self.emit_repeat(inline_run);
                let unpacked = self.unpack_word_lanes(packed);
                self.emit_word(&unpacked);
                self.prev_word = Some(unpacked);
            }
        }
    }

    fn snapshot(&self, status: &CoreStatus) -> DecodedCapture {
        DecodedCapture {
            probe_width: self.probe_width,
            samples: self.buf.snapshot_samples(),
            trigger_index: None,
            total_samples: status.sample_count.max(self.buf.cycle_count()),
            wrapped: status.wrapped,
            dropped_cycles: status.dropped_cycles,
        }
    }
}

/// Decodes a `Balanced` (`dbg_core_balanced` + `dbg_rle_coalescer`) 32-bit packet
/// stream into a sparse change-only [`DecodedCapture`] without expanding RLE runs.
pub fn decode_balanced_stream_sparse(
    probe_width: usize,
    enable_mask: &[bool],
    stream_words: &[u32],
    status: &CoreStatus,
) -> Result<DecodedCapture> {
    let mut decoder = BalancedSparseDecoder::new(
        probe_width,
        enable_mask,
        Some(DEFAULT_MAX_SPARSE_TRANSITIONS),
    )?;
    decoder.push_words(stream_words);
    Ok(decoder.snapshot(status))
}

/// Decodes a `Full` profile **bit-exact raw** capture stream (`raw_bypass = 1`)
/// into a sparse change-only [`DecodedCapture`].
pub fn decode_full_raw_bitstream_sparse(
    probe_width: usize,
    enable_mask: &[bool],
    total_valid_bits: usize,
    stream_words: &[u32],
    status: &CoreStatus,
) -> Result<DecodedCapture> {
    if probe_width == 0 || enable_mask.len() != probe_width {
        return Err(InterfaceError::InvalidArgument(
            "enable_mask length must equal probe_width".into(),
        ));
    }
    let active_indices: Vec<usize> = enable_mask
        .iter()
        .enumerate()
        .filter_map(|(i, &en)| en.then_some(i))
        .collect();
    let k = active_indices.len();
    if k == 0 {
        return Err(InterfaceError::InvalidArgument(
            "enable_mask must enable at least one signal".into(),
        ));
    }

    let mut reader = BitReader::new(stream_words, total_valid_bits);
    let mut buf = SparseSampleBuffer::new(None);
    let mut cycle = 0u64;
    while let Some(compacted) = reader.read_bits_vec(k) {
        buf.push(
            cycle,
            scatter_compacted_words(probe_width, &active_indices, &compacted),
        );
        cycle = cycle.saturating_add(1);
    }

    Ok(DecodedCapture {
        probe_width,
        samples: buf.snapshot_samples(),
        trigger_index: None,
        total_samples: status.sample_count.max(buf.cycle_count()),
        wrapped: status.wrapped,
        dropped_cycles: status.dropped_cycles,
    })
}

#[allow(clippy::too_many_arguments)]
fn decode_full_page_sparse(
    probe_width: usize,
    active_indices: &[usize],
    k: usize,
    active_bytes: usize,
    reader: &mut impl BitSource,
    cycle: &mut u64,
    prev: &mut Option<Vec<u32>>,
    buf: &mut SparseSampleBuffer,
) {
    'page: while reader.remaining() > 0 {
        let Some(b0) = reader.read_bit() else {
            break;
        };
        if !b0 {
            // 0 + K-bit raw sample
            let Some(compacted) = reader.read_bits_vec(k) else {
                break;
            };
            buf.push(
                *cycle,
                scatter_compacted_words(probe_width, active_indices, &compacted),
            );
            *cycle = cycle.saturating_add(1);
            *prev = Some(compacted);
        } else {
            let Some(b1) = reader.read_bit() else {
                break;
            };
            if !b1 {
                // 10 + 4b short RLE (1..16 repeats of prev)
                let Some(r_m1) = reader.read_u64(4) else {
                    break;
                };
                if prev.is_some() {
                    let repeats = r_m1 + 1;
                    buf.advance_repeat(repeats);
                    *cycle = cycle.saturating_add(repeats);
                }
            } else {
                let Some(b2) = reader.read_bit() else {
                    break;
                };
                if !b2 {
                    // 110 + 12b long RLE (1..4096 repeats of prev)
                    let Some(r_m1) = reader.read_u64(12) else {
                        break;
                    };
                    if prev.is_some() {
                        let repeats = r_m1 + 1;
                        buf.advance_repeat(repeats);
                        *cycle = cycle.saturating_add(repeats);
                    }
                } else {
                    let Some(b3) = reader.read_bit() else {
                        break;
                    };
                    if b3 {
                        // 1111 = EOP sentinel
                        break;
                    }
                    let Some(b4) = reader.read_bit() else {
                        break;
                    };
                    if !b4 {
                        // 11100 + 15b seq + K-bit baseline Keyframe
                        let Some(_seq) = reader.read_u64(15) else {
                            break;
                        };
                        let Some(compacted) = reader.read_bits_vec(k) else {
                            break;
                        };
                        buf.push(
                            *cycle,
                            scatter_compacted_words(probe_width, active_indices, &compacted),
                        );
                        *cycle = cycle.saturating_add(1);
                        *prev = Some(compacted);
                    } else {
                        // 11101 + active_bytes mask + changed bytes (Sparse-Byte Delta)
                        let Some(byte_mask) = reader.read_u64(active_bytes) else {
                            break;
                        };
                        let mut cur = prev
                            .clone()
                            .unwrap_or_else(|| vec![0u32; k.div_ceil(32).max(1)]);
                        for byte_i in 0..active_bytes {
                            if ((byte_mask >> byte_i) & 1) != 0 {
                                let Some(bval) = reader.read_u64(8) else {
                                    break 'page;
                                };
                                let limb = (byte_i * 8) / 32;
                                let shift = (byte_i * 8) % 32;
                                cur[limb] =
                                    (cur[limb] & !(0xFFu32 << shift)) | ((bval as u32) << shift);
                            }
                        }
                        buf.push(
                            *cycle,
                            scatter_compacted_words(probe_width, active_indices, &cur),
                        );
                        *cycle = cycle.saturating_add(1);
                        *prev = Some(cur);
                    }
                }
            }
        }
    }
}

/// Decodes a `Full` profile **paged bitstream RLE / Sparse-Byte Delta** stream
/// (`raw_bypass = 0`) into a sparse change-only [`DecodedCapture`], handling
/// RLE tokens in O(1) without expanding idle cycles.
pub fn decode_full_paged_bitstream_sparse(
    probe_width: usize,
    ram_width: usize,
    page_words: usize,
    enable_mask: &[bool],
    stream_words: &[u32],
    status: &CoreStatus,
) -> Result<DecodedCapture> {
    if probe_width == 0 || enable_mask.len() != probe_width || ram_width == 0 || page_words == 0 {
        return Err(InterfaceError::InvalidArgument(
            "invalid Full paged decode parameters".into(),
        ));
    }
    let active_indices: Vec<usize> = enable_mask
        .iter()
        .enumerate()
        .filter_map(|(i, &en)| en.then_some(i))
        .collect();
    let k = active_indices.len();
    if k == 0 || k > 128 {
        return Err(InterfaceError::InvalidArgument(
            "Full paged decode requires 1..=128 enabled bits".into(),
        ));
    }
    let active_bytes = k.div_ceil(8);
    let page_bits = page_words * ram_width;
    let max_stream_bits = stream_words.len() * 32;

    let (first_page_bit, total_bits) = if status.wrapped {
        let skip_entries = (page_words - (usize::from(status.write_ptr) % page_words)) % page_words;
        let total_entries = max_stream_bits / ram_width;
        (
            (skip_entries * ram_width).min(max_stream_bits),
            (total_entries * ram_width).min(max_stream_bits),
        )
    } else if status.write_ptr > 0 {
        (
            0usize,
            (usize::from(status.write_ptr) * ram_width).min(max_stream_bits),
        )
    } else {
        (0usize, max_stream_bits)
    };

    let mut buf = SparseSampleBuffer::new(None);
    let mut cycle = 0u64;
    let mut prev: Option<Vec<u32>> = None;

    let mut start_bit = first_page_bit;
    while start_bit < total_bits {
        let end_bit = (start_bit + page_bits).min(total_bits);
        let mut reader = BitReader {
            words: stream_words,
            bit_pos: start_bit,
            bit_limit: end_bit,
        };
        start_bit = end_bit;
        decode_full_page_sparse(
            probe_width,
            &active_indices,
            k,
            active_bytes,
            &mut reader,
            &mut cycle,
            &mut prev,
            &mut buf,
        );
    }

    Ok(DecodedCapture {
        probe_width,
        samples: buf.snapshot_samples(),
        trigger_index: None,
        total_samples: status.sample_count.max(buf.cycle_count()),
        wrapped: status.wrapped,
        dropped_cycles: status.dropped_cycles,
    })
}

enum StreamingDecoderState {
    SimpleRaw {
        probe_width: usize,
        words_per_entry: usize,
        last_word_mask: u32,
        pending_words: Vec<u32>,
        cycle: u64,
        buf: SparseSampleBuffer,
    },
    Balanced(BalancedSparseDecoder),
    FullRaw {
        probe_width: usize,
        active_indices: Vec<usize>,
        k: usize,
        bits: BitQueue,
        cycle: u64,
        buf: SparseSampleBuffer,
    },
    FullPaged {
        probe_width: usize,
        active_indices: Vec<usize>,
        k: usize,
        active_bytes: usize,
        ram_width: usize,
        page_bits: usize,
        bits: BitQueue,
        cycle: u64,
        prev: Option<Vec<u32>>,
        buf: SparseSampleBuffer,
    },
}

/// Incremental, bounded-memory sparse decoder for real-time hardware debugger
/// streaming across all capture profiles (`Simple`, `Balanced`, `Full` raw/paged).
///
/// Consumes 32-bit transport stream words incrementally without ever losing
/// packet or page alignment, tracks RLE runs in O(1) time/memory, and keeps
/// transition memory bounded via a rolling window.
pub struct StreamingCaptureDecoder {
    state: StreamingDecoderState,
    drained_incremental: bool,
}

impl StreamingCaptureDecoder {
    pub fn new(
        info: &CoreInfo,
        enable_mask: &[bool],
        use_rle: bool,
        max_transitions: usize,
    ) -> Result<Self> {
        let probe_w = usize::from(info.probe_width).max(1);
        let mut mask = enable_mask.to_vec();
        mask.resize(probe_w, false);
        let cap = max_transitions.max(1);

        let state = if info.profile == DebugProfile::Full || info.has_cap(CAP_BIT_EXACT) {
            let active_indices: Vec<usize> = mask
                .iter()
                .enumerate()
                .filter_map(|(i, &en)| en.then_some(i))
                .collect();
            let k = active_indices.len();
            if k == 0 || k > 128 {
                return Err(InterfaceError::InvalidArgument(
                    "Full streaming decode requires 1..=128 enabled bits".into(),
                ));
            }
            let ram_w = usize::from(info.ram_width);
            let page_w = usize::from(info.page_words);
            if use_rle && page_w > 0 && ram_w > 0 {
                StreamingDecoderState::FullPaged {
                    probe_width: probe_w,
                    active_indices,
                    k,
                    active_bytes: k.div_ceil(8),
                    ram_width: ram_w,
                    page_bits: page_w * ram_w,
                    bits: BitQueue::default(),
                    cycle: 0,
                    prev: None,
                    buf: SparseSampleBuffer::new(Some(cap)),
                }
            } else {
                StreamingDecoderState::FullRaw {
                    probe_width: probe_w,
                    active_indices,
                    k,
                    bits: BitQueue::default(),
                    cycle: 0,
                    buf: SparseSampleBuffer::new(Some(cap)),
                }
            }
        } else if info.profile == DebugProfile::Balanced
            || (info.has_cap(CAP_COMPACTOR) && info.has_cap(CAP_POW2_PACK))
        {
            StreamingDecoderState::Balanced(BalancedSparseDecoder::new(probe_w, &mask, Some(cap))?)
        } else {
            let words_per_entry = probe_w.div_ceil(32);
            let last_word_mask = if probe_w.is_multiple_of(32) {
                u32::MAX
            } else {
                (1u32 << (probe_w % 32)) - 1
            };
            StreamingDecoderState::SimpleRaw {
                probe_width: probe_w,
                words_per_entry,
                last_word_mask,
                pending_words: Vec::new(),
                cycle: 0,
                buf: SparseSampleBuffer::new(Some(cap)),
            }
        };

        Ok(Self {
            state,
            drained_incremental: false,
        })
    }

    /// Feeds newly received 32-bit transport stream words into the incremental decoder.
    pub fn push_words(&mut self, words: &[u32]) {
        if words.is_empty() {
            return;
        }
        match &mut self.state {
            StreamingDecoderState::SimpleRaw {
                words_per_entry,
                last_word_mask,
                pending_words,
                cycle,
                buf,
                ..
            } => {
                let mut combined = Vec::new();
                let slice: &[u32] = if pending_words.is_empty() {
                    words
                } else {
                    combined.reserve(pending_words.len() + words.len());
                    combined.extend_from_slice(pending_words);
                    combined.extend_from_slice(words);
                    pending_words.clear();
                    &combined
                };
                let mut chunks = slice.chunks_exact(*words_per_entry);
                for chunk in &mut chunks {
                    let mut entry = chunk.to_vec();
                    if let Some(last) = entry.last_mut() {
                        *last &= *last_word_mask;
                    }
                    buf.push(*cycle, entry);
                    *cycle = cycle.saturating_add(1);
                }
                pending_words.extend_from_slice(chunks.remainder());
            }
            StreamingDecoderState::Balanced(dec) => dec.push_words(words),
            StreamingDecoderState::FullRaw {
                probe_width,
                active_indices,
                k,
                bits,
                cycle,
                buf,
            } => {
                bits.push_words(words);
                let mut consumed = 0usize;
                {
                    let mut reader = bits.reader(bits.available_bits());
                    while let Some(compacted) = reader.read_bits_vec(*k) {
                        buf.push(
                            *cycle,
                            scatter_compacted_words(*probe_width, active_indices, &compacted),
                        );
                        *cycle = cycle.saturating_add(1);
                        consumed += *k;
                    }
                }
                if consumed > 0 {
                    bits.consume_bits(consumed);
                }
            }
            StreamingDecoderState::FullPaged {
                probe_width,
                active_indices,
                k,
                active_bytes,
                ram_width,
                page_bits,
                bits,
                cycle,
                prev,
                buf,
            } => {
                bits.push_words(words);
                while bits.available_bits() >= *page_bits {
                    // Self-healing page alignment: every intact Full paged-mode page
                    // begins with a `11100` Keyframe token. If a hardware FIFO overflow
                    // dropped BRAM words mid-page, advance one `ram_width` BRAM entry at
                    // a time until we re-lock onto the next page Keyframe.
                    if !Self::full_paged_has_peekable_partial(bits, *k) {
                        bits.consume_bits(*ram_width);
                        continue;
                    }
                    let mut reader = bits.reader(*page_bits);
                    decode_full_page_sparse(
                        *probe_width,
                        active_indices,
                        *k,
                        *active_bytes,
                        &mut reader,
                        cycle,
                        prev,
                        buf,
                    );
                    bits.consume_bits(*page_bits);
                }
            }
        }
    }

    fn full_paged_has_peekable_partial(bits: &BitQueue, k: usize) -> bool {
        // Every Full paged-mode page begins with a `11100` Keyframe token
        // (5b header + 15b seq + K-bit sample). Requiring that prefix
        // prevents trailing gearbox zero-padding from being misread as
        // bogus `0 + K` raw samples when `page_bits` is not 32-bit aligned.
        bits.available_bits() >= 20 + k
            && bits.bit_at(0) == Some(true)
            && bits.bit_at(1) == Some(true)
            && bits.bit_at(2) == Some(true)
            && bits.bit_at(3) == Some(false)
            && bits.bit_at(4) == Some(false)
    }

    /// Returns `true` if at least one sample has been decoded (including any
    /// valid keyframe-prefixed in-progress partial page in `Full` paged mode).
    pub fn has_samples(&self) -> bool {
        match &self.state {
            StreamingDecoderState::SimpleRaw { buf, .. }
            | StreamingDecoderState::FullRaw { buf, .. } => buf.last_sample.is_some(),
            StreamingDecoderState::Balanced(dec) => dec.buf.last_sample.is_some(),
            StreamingDecoderState::FullPaged { buf, bits, k, .. } => {
                buf.last_sample.is_some() || Self::full_paged_has_peekable_partial(bits, *k)
            }
        }
    }

    /// Returns the total number of cycles decoded so far (including completed
    /// pages; partial in-progress `Full` pages are reflected in [`Self::snapshot`]).
    pub fn committed_cycles(&self) -> u64 {
        match &self.state {
            StreamingDecoderState::SimpleRaw { cycle, .. }
            | StreamingDecoderState::FullRaw { cycle, .. }
            | StreamingDecoderState::FullPaged { cycle, .. } => *cycle,
            StreamingDecoderState::Balanced(dec) => dec.cycle,
        }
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
        let buf = match &mut self.state {
            StreamingDecoderState::SimpleRaw { buf, .. }
            | StreamingDecoderState::FullRaw { buf, .. }
            | StreamingDecoderState::FullPaged { buf, .. } => buf,
            StreamingDecoderState::Balanced(dec) => &mut dec.buf,
        };
        out.extend(buf.samples.drain(..));
        buf.last_sample.as_ref().map(|s| s.cycle)
    }

    /// Peeks any in-progress partial page in `Full` paged mode without mutating
    /// committed decoder state, returning `(partial_samples, latest_partial_cycle)`.
    pub fn peek_partial_page(&self) -> (Vec<DecodedSample>, Option<u64>) {
        let StreamingDecoderState::FullPaged {
            probe_width,
            active_indices,
            k,
            active_bytes,
            bits,
            cycle,
            prev,
            buf,
            ..
        } = &self.state
        else {
            return (Vec::new(), None);
        };
        if !Self::full_paged_has_peekable_partial(bits, *k) {
            return (Vec::new(), None);
        }
        let mut tail_buf = SparseSampleBuffer::new(None);
        tail_buf.last_sample = buf.last_sample.clone();
        let mut peek_cycle = *cycle;
        let mut peek_prev = prev.clone();
        let mut reader = bits.reader(bits.available_bits());
        decode_full_page_sparse(
            *probe_width,
            active_indices,
            *k,
            *active_bytes,
            &mut reader,
            &mut peek_cycle,
            &mut peek_prev,
            &mut tail_buf,
        );
        let latest = tail_buf.last_sample.as_ref().map(|s| s.cycle);
        (tail_buf.samples.into_iter().collect(), latest)
    }

    /// Produces a sparse [`DecodedCapture`] snapshot for UI rendering without
    /// consuming any partially received packet or page bytes.
    ///
    /// **Note:** Mutually exclusive with [`Self::drain_incremental`]; once samples
    /// have been drained incrementally, the decoder no longer retains prior history.
    pub fn snapshot(&self, status: &CoreStatus) -> DecodedCapture {
        debug_assert!(
            !self.drained_incremental,
            "StreamingCaptureDecoder::snapshot() must not be called after drain_incremental()"
        );
        match &self.state {
            StreamingDecoderState::SimpleRaw {
                probe_width, buf, ..
            }
            | StreamingDecoderState::FullRaw {
                probe_width, buf, ..
            } => DecodedCapture {
                probe_width: *probe_width,
                samples: buf.snapshot_samples(),
                trigger_index: None,
                total_samples: status.sample_count.max(buf.cycle_count()),
                wrapped: status.wrapped,
                dropped_cycles: status.dropped_cycles,
            },
            StreamingDecoderState::Balanced(dec) => dec.snapshot(status),
            StreamingDecoderState::FullPaged {
                probe_width,
                active_indices,
                k,
                active_bytes,
                bits,
                cycle,
                prev,
                buf,
                ..
            } => {
                let mut samples = buf.snapshot_samples();
                if Self::full_paged_has_peekable_partial(bits, *k) {
                    // Decode the current partial page into a tiny temporary buffer
                    // seeded with our committed tail so live updates stay smooth
                    // without cloning the whole history or advancing the page cursor.
                    let mut tail_buf = SparseSampleBuffer::new(None);
                    tail_buf.last_sample = buf.last_sample.clone();
                    let mut peek_cycle = *cycle;
                    let mut peek_prev = prev.clone();
                    let mut reader = bits.reader(bits.available_bits());
                    decode_full_page_sparse(
                        *probe_width,
                        active_indices,
                        *k,
                        *active_bytes,
                        &mut reader,
                        &mut peek_cycle,
                        &mut peek_prev,
                        &mut tail_buf,
                    );
                    if !tail_buf.samples.is_empty() {
                        if let (Some(committed_back), Some(first_partial)) =
                            (samples.last(), tail_buf.samples.front())
                            && samples.len() >= 2
                            && samples[samples.len() - 2].words == committed_back.words
                            && first_partial.cycle > committed_back.cycle
                        {
                            samples.pop();
                        }
                        samples.extend(tail_buf.samples.iter().cloned());
                    }
                    if let Some(tail_last) = tail_buf.last_sample {
                        let extend_existing_tail = samples.len() >= 2
                            && samples[samples.len() - 2].words == samples[samples.len() - 1].words
                            && samples[samples.len() - 1].words == tail_last.words;
                        if let Some(last) = samples.last_mut() {
                            if tail_last.cycle > last.cycle {
                                if extend_existing_tail {
                                    last.cycle = tail_last.cycle;
                                } else {
                                    samples.push(tail_last);
                                }
                            }
                        } else {
                            samples.push(tail_last);
                        }
                    }
                }
                let span_cycles = match (samples.first(), samples.last()) {
                    (Some(first), Some(last)) => {
                        last.cycle.saturating_sub(first.cycle).saturating_add(1)
                    }
                    _ => 0,
                };
                DecodedCapture {
                    probe_width: *probe_width,
                    samples,
                    trigger_index: None,
                    total_samples: status.sample_count.max(span_cycles),
                    wrapped: status.wrapped,
                    dropped_cycles: status.dropped_cycles,
                }
            }
        }
    }
}
