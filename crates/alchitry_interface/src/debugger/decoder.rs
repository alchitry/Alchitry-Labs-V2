//! Sample decoders and host-side butterfly compactor routing solver for the
//! Alchitry in-chip hardware debugger.

use crate::error::{InterfaceError, Result};

use super::protocol::CoreStatus;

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

    // Reconstruct the trigger sample index relative to the retained window
    let trig_cycle_low = u64::from(status.trigger_pos);
    let trigger_index = if sample_count == 0 {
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
