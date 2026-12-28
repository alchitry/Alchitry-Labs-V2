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

fn scatter_compacted_sample(
    probe_width: usize,
    active_indices: &[usize],
    compacted: &[u32],
    cycle: u64,
) -> DecodedSample {
    let limbs = probe_width.div_ceil(32).max(1);
    let mut scattered = vec![0u32; limbs];
    for (k_i, &orig_bit) in active_indices.iter().enumerate() {
        let bit_val = (compacted[k_i / 32] >> (k_i % 32)) & 1;
        if bit_val != 0 {
            scattered[orig_bit / 32] |= 1u32 << (orig_bit % 32);
        }
    }
    DecodedSample {
        cycle,
        words: scattered,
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
