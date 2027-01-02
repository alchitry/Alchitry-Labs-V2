use serde::{Deserialize, Serialize};

use crate::{
    block::push_dedup_transition,
    loader::{
        detect_clock_period_ps, extract_rising_edges, find_primary_clock, group_is_empty,
        looks_like_clock_name,
    },
    packed_bits::{BitState, PackedBits, packed_byte_len},
    summary::{
        SUPER_BLOCK_STRIDE, TRANSITION_BLOCK_MASK, TRANSITION_BLOCK_SIZE, TRANSITION_SUBCHUNK_SIZE,
    },
    transitions::WaveTransitions,
    value::{SignalValueKind, Transition, ValueRadix, ValueSearchQuery},
};

/// Structural shape of a top-level or captured port, used to expand packed arrays and structs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortShape {
    pub lucid_name: String,
    pub sv_name: String,
    pub direction: String,
    pub signed: bool,
    pub bits: u32,
    pub layout: Layout,
}

/// Recursive bit-slice layout for packed arrays and structs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Layout {
    Bits,
    Array {
        len: u32,
        stride: u32,
        elem: Box<Layout>,
    },
    Struct {
        members: Vec<(String, u32, u32, bool, Layout)>,
    },
}

/// Controls how top-level scopes are grouped when loading a waveform trace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScopeStyle {
    /// Target DUT with structured `Ports` / `Internal` / `Submodules` groups.
    #[default]
    Dut,
    /// Top-level HDL testbench with top signals and direct child DUT groups.
    Testbench,
}

/// Semantic role of a waveform signal, used for grouping and subtle color coding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalRole {
    Input,
    Output,
    InOut,
    Internal,
    Clock,
}

/// Maximum bit width of a multi-bit vector that can be expanded into individual 1-bit traces.
pub const MAX_EXPANDABLE_BIT_CHILDREN: u32 = 256;

/// One signal row (possibly with expandable array/struct/DFF children).
#[derive(Clone, Debug)]
pub struct WaveSignal {
    pub id: String,
    pub name: String,
    pub full_path: String,
    pub bits: u32,
    pub signed: bool,
    /// Declared/eager semantic role. Prefer [`Self::role`] or [`Self::role_without_loading`]
    /// so lazily decoded clock signals report [`SignalRole::Clock`].
    pub role: SignalRole,
    /// Eagerly known clock flag. Prefer [`Self::is_clock`] or [`Self::is_clock_without_loading`]
    /// so lazily decoded signals match eager clock classification.
    pub is_clock: bool,
    pub default_radix: ValueRadix,
    pub transitions: WaveTransitions,
    pub children: Vec<WaveSignal>,
}

impl WaveSignal {
    /// Returns `true` if this signal's transitions are already materialized in memory
    /// (never triggers lazy decoding).
    #[inline]
    pub fn is_loaded(&self) -> bool {
        self.transitions.is_loaded()
    }

    /// Returns `true` if this signal is a clock, decoding lazily backed signals if needed
    /// for exact parity with eager waveform loading.
    #[inline]
    pub fn is_clock(&self) -> bool {
        if self.is_clock {
            return true;
        }
        self.transitions.lazy_is_clock().unwrap_or(false)
    }

    /// Returns `true` if this signal is a clock without forcing lazy decoding.
    ///
    /// Once loaded, returns the exact decoded classification; while still unloaded, falls back
    /// to a zero-cost name heuristic (`clk`, `clock`, `clk_*`, `*_clk`) for 1-bit signals.
    #[inline]
    pub fn is_clock_without_loading(&self) -> bool {
        if self.is_clock {
            return true;
        }
        if let Some(loaded_is_clock) = self.transitions.lazy_is_clock_if_loaded() {
            return loaded_is_clock;
        }
        if self.transitions.is_lazy() && !self.transitions.is_slice() {
            return self.bits == 1 && looks_like_clock_name(&self.name);
        }
        false
    }

    /// Returns the effective [`SignalRole`] (promoting lazily detected clocks to
    /// [`SignalRole::Clock`]).
    #[inline]
    pub fn role(&self) -> SignalRole {
        if self.is_clock() {
            SignalRole::Clock
        } else {
            self.role
        }
    }

    /// Returns the effective [`SignalRole`] without triggering lazy decoding.
    #[inline]
    pub fn role_without_loading(&self) -> SignalRole {
        if self.is_clock_without_loading() {
            SignalRole::Clock
        } else {
            self.role
        }
    }

    /// Returns the value active at `time_ps`, if any transition occurred at or before it.
    pub fn value_at(&self, time_ps: u64) -> Option<SignalValueKind> {
        let raw = self.transitions.raw_view();
        let idx = raw.partition_point_time_le(time_ps);
        idx.checked_sub(1).and_then(|i| raw.value_at(i))
    }

    /// Non-blocking variant of [`Self::value_at`]: returns `None` if this signal is still unloaded.
    #[inline]
    pub fn value_at_if_loaded(&self, time_ps: u64) -> Option<Option<SignalValueKind>> {
        if !self.is_loaded() {
            return None;
        }
        Some(self.value_at(time_ps))
    }

    /// Returns the previous transition strictly before `time_ps`.
    pub fn prev_edge(&self, time_ps: u64) -> Option<u64> {
        let raw = self.transitions.raw_view();
        let idx = raw.partition_point_time_lt(time_ps);
        if !self.transitions.is_slice() {
            return idx.checked_sub(1).and_then(|i| raw.time_at(i));
        }
        if idx == 0 {
            return None;
        }
        let mut hi = idx - 1;
        if hi == 0 {
            return raw.time_at(0);
        }
        let cur_val = raw.value_at(hi);
        let expected_u64 = cur_val.as_ref().and_then(SignalValueKind::to_u64);
        let sb_size = SUPER_BLOCK_STRIDE * TRANSITION_BLOCK_SIZE;
        let sb_mask = sb_size - 1;
        let sub_mask = TRANSITION_SUBCHUNK_SIZE - 1;

        // Invariant: every transition in `hi..idx` equals `cur_val`.
        while hi > 0 {
            if let Some(exp) = expected_u64 {
                if (hi & sb_mask) == 0
                    && hi >= sb_size
                    && self
                        .transitions
                        .range_is_constant_u64(hi - sb_size, hi, exp)
                {
                    hi -= sb_size;
                    continue;
                }
                if (hi & TRANSITION_BLOCK_MASK) == 0
                    && hi >= TRANSITION_BLOCK_SIZE
                    && self
                        .transitions
                        .range_is_constant_u64(hi - TRANSITION_BLOCK_SIZE, hi, exp)
                {
                    hi -= TRANSITION_BLOCK_SIZE;
                    continue;
                }
                if (hi & sub_mask) == 0
                    && hi >= TRANSITION_SUBCHUNK_SIZE
                    && self.transitions.range_is_constant_u64(
                        hi - TRANSITION_SUBCHUNK_SIZE,
                        hi,
                        exp,
                    )
                {
                    hi -= TRANSITION_SUBCHUNK_SIZE;
                    continue;
                }
            }
            if raw.value_at(hi - 1) != cur_val {
                return raw.time_at(hi);
            }
            hi -= 1;
        }
        raw.time_at(0)
    }

    /// Returns the next transition strictly after `time_ps`.
    pub fn next_edge(&self, time_ps: u64) -> Option<u64> {
        let raw = self.transitions.raw_view();
        let idx = raw.partition_point_time_le(time_ps);
        if !self.transitions.is_slice() {
            return raw.time_at(idx);
        }
        let len = raw.len();
        if idx >= len {
            return None;
        }
        if idx == 0 {
            return raw.time_at(0);
        }
        let prev_val = raw.value_at(idx - 1);
        let expected_u64 = prev_val.as_ref().and_then(SignalValueKind::to_u64);
        let sb_size = SUPER_BLOCK_STRIDE * TRANSITION_BLOCK_SIZE;
        let sb_mask = sb_size - 1;
        let sub_mask = TRANSITION_SUBCHUNK_SIZE - 1;

        let mut i = idx;
        while i < len {
            if let Some(exp) = expected_u64 {
                if (i & sb_mask) == 0
                    && i + sb_size <= len
                    && self.transitions.range_is_constant_u64(i, i + sb_size, exp)
                {
                    i += sb_size;
                    continue;
                }
                if (i & TRANSITION_BLOCK_MASK) == 0
                    && i + TRANSITION_BLOCK_SIZE <= len
                    && self
                        .transitions
                        .range_is_constant_u64(i, i + TRANSITION_BLOCK_SIZE, exp)
                {
                    i += TRANSITION_BLOCK_SIZE;
                    continue;
                }
                if (i & sub_mask) == 0
                    && i + TRANSITION_SUBCHUNK_SIZE <= len
                    && self
                        .transitions
                        .range_is_constant_u64(i, i + TRANSITION_SUBCHUNK_SIZE, exp)
                {
                    i += TRANSITION_SUBCHUNK_SIZE;
                    continue;
                }
            }
            if raw.value_at(i) != prev_val {
                return raw.time_at(i);
            }
            i += 1;
        }
        None
    }

    /// Returns the previous transition strictly before `time_ps` where bit `bit_index` changed value,
    /// without materializing an expanded 1-bit signal.
    pub fn prev_bit_edge(&self, time_ps: u64, bit_index: u32) -> Option<u64> {
        let bit_pos = bit_index as usize;
        let raw = self.transitions.raw_view();
        let idx = raw.partition_point_time_lt(time_ps);
        if idx == 0 {
            return None;
        }
        let mut hi = idx - 1;
        let cur_bit = raw.bit_at(hi, bit_pos)?;
        if hi == 0 {
            return raw.time_at(0);
        }
        let sb_size = SUPER_BLOCK_STRIDE * TRANSITION_BLOCK_SIZE;
        let sb_mask = sb_size - 1;
        let sub_mask = TRANSITION_SUBCHUNK_SIZE - 1;

        // Invariant: bit `bit_pos` equals `cur_bit` across `hi..idx`.
        while hi > 0 {
            if (hi & sb_mask) == 0
                && hi >= sb_size
                && self
                    .transitions
                    .range_bit_is_constant(hi - sb_size, hi, bit_pos, cur_bit)
            {
                hi -= sb_size;
                continue;
            }
            if (hi & TRANSITION_BLOCK_MASK) == 0
                && hi >= TRANSITION_BLOCK_SIZE
                && self.transitions.range_bit_is_constant(
                    hi - TRANSITION_BLOCK_SIZE,
                    hi,
                    bit_pos,
                    cur_bit,
                )
            {
                hi -= TRANSITION_BLOCK_SIZE;
                continue;
            }
            if (hi & sub_mask) == 0
                && hi >= TRANSITION_SUBCHUNK_SIZE
                && self.transitions.range_bit_is_constant(
                    hi - TRANSITION_SUBCHUNK_SIZE,
                    hi,
                    bit_pos,
                    cur_bit,
                )
            {
                hi -= TRANSITION_SUBCHUNK_SIZE;
                continue;
            }
            let prev_bit = raw.bit_at(hi - 1, bit_pos)?;
            if prev_bit != cur_bit {
                return raw.time_at(hi);
            }
            hi -= 1;
        }
        raw.time_at(0)
    }

    /// Returns the next transition strictly after `time_ps` where bit `bit_index` changed value,
    /// without materializing an expanded 1-bit signal.
    pub fn next_bit_edge(&self, time_ps: u64, bit_index: u32) -> Option<u64> {
        let bit_pos = bit_index as usize;
        let raw = self.transitions.raw_view();
        let idx = raw.partition_point_time_le(time_ps);
        let len = raw.len();
        if idx >= len {
            return None;
        }
        let prev_bit = idx.checked_sub(1).and_then(|i| raw.bit_at(i, bit_pos));
        let sb_size = SUPER_BLOCK_STRIDE * TRANSITION_BLOCK_SIZE;
        let sb_mask = sb_size - 1;
        let sub_mask = TRANSITION_SUBCHUNK_SIZE - 1;

        let mut i = idx;
        while i < len {
            if let Some(exp) = prev_bit {
                if (i & sb_mask) == 0
                    && i + sb_size <= len
                    && self
                        .transitions
                        .range_bit_is_constant(i, i + sb_size, bit_pos, exp)
                {
                    i += sb_size;
                    continue;
                }
                if (i & TRANSITION_BLOCK_MASK) == 0
                    && i + TRANSITION_BLOCK_SIZE <= len
                    && self.transitions.range_bit_is_constant(
                        i,
                        i + TRANSITION_BLOCK_SIZE,
                        bit_pos,
                        exp,
                    )
                {
                    i += TRANSITION_BLOCK_SIZE;
                    continue;
                }
                if (i & sub_mask) == 0
                    && i + TRANSITION_SUBCHUNK_SIZE <= len
                    && self.transitions.range_bit_is_constant(
                        i,
                        i + TRANSITION_SUBCHUNK_SIZE,
                        bit_pos,
                        exp,
                    )
                {
                    i += TRANSITION_SUBCHUNK_SIZE;
                    continue;
                }
            }
            let cur_bit = raw.bit_at(i, bit_pos)?;
            if prev_bit != Some(cur_bit) {
                return raw.time_at(i);
            }
            i += 1;
        }
        None
    }

    /// Returns timestamps of all transitions where this signal matches `query`.
    pub fn matching_transitions(&self, query: &ValueSearchQuery) -> Vec<u64> {
        self.transitions
            .iter()
            .filter(|transition| transition.value.matches_query(query, self.signed))
            .map(|transition| transition.time_ps)
            .collect()
    }

    /// Returns the previous transition strictly before `time_ps` matching `query`.
    pub fn prev_value_match(&self, time_ps: u64, query: &ValueSearchQuery) -> Option<u64> {
        let raw = self.transitions.raw_view();
        let idx = raw.partition_point_time_lt(time_ps);
        raw.iter_range(0..idx)
            .rev()
            .find(|transition| transition.value.matches_query(query, self.signed))
            .map(|transition| transition.time_ps)
    }

    /// Returns the next transition strictly after `time_ps` matching `query`.
    pub fn next_value_match(&self, time_ps: u64, query: &ValueSearchQuery) -> Option<u64> {
        let raw = self.transitions.raw_view();
        let idx = raw.partition_point_time_le(time_ps);
        raw.iter_range(idx..raw.len())
            .find(|transition| transition.value.matches_query(query, self.signed))
            .map(|transition| transition.time_ps)
    }

    /// Returns `(min, max)` numeric range across all resolvable transitions in O(1)
    /// using precomputed summaries, interpreting values as `signed` or unsigned.
    #[inline]
    pub fn numeric_range_signed(&self, signed: bool) -> Option<(f64, f64)> {
        self.transitions
            .global_summary()
            .and_then(|s| s.numeric_range(signed))
    }

    /// Non-blocking variant of [`Self::numeric_range_signed`]: returns `None` if still unloaded.
    #[inline]
    pub fn numeric_range_signed_if_loaded(&self, signed: bool) -> Option<Option<(f64, f64)>> {
        if !self.is_loaded() {
            return None;
        }
        Some(self.numeric_range_signed(signed))
    }

    /// Returns `(min, max)` numeric range across all resolvable transitions (for Analog view) in O(1).
    #[inline]
    pub fn numeric_range(&self) -> Option<(f64, f64)> {
        self.numeric_range_signed(self.signed)
    }

    /// Non-blocking variant of [`Self::numeric_range`]: returns `None` if still unloaded.
    #[inline]
    pub fn numeric_range_if_loaded(&self) -> Option<Option<(f64, f64)>> {
        self.numeric_range_signed_if_loaded(self.signed)
    }

    /// Returns `true` if this signal never changes value (0 or 1 distinct values).
    ///
    /// Always reflects the live [`WaveTransitions`] series (O(1) for regular tracks and
    /// `<= 64`-bit two-state slices, cached once for wide/4-state slices).
    #[inline]
    pub fn is_static(&self) -> bool {
        self.transitions.is_static_series()
    }

    /// Non-blocking variant of [`Self::is_static`]: returns `None` if still unloaded.
    #[inline]
    pub fn is_static_if_loaded(&self) -> Option<bool> {
        self.transitions.is_static_if_loaded()
    }

    /// Returns `true` if this signal is a plain multi-bit vector (no structural
    /// array/struct/DFF children) that can be lazily expanded into individual 1-bit traces.
    pub fn can_expand_bits(&self) -> bool {
        if self.bits <= 1 || self.bits > MAX_EXPANDABLE_BIT_CHILDREN || !self.children.is_empty() {
            return false;
        }
        if let Some(non_bv) = self.transitions.is_non_bit_vector_without_loading() {
            return !non_bv;
        }
        self.transitions
            .raw_view()
            .value_at(0)
            .is_none_or(|v| !matches!(v, SignalValueKind::Real(_) | SignalValueKind::Text(_)))
    }

    /// Extracts a single bit (`bit_index` in `0..self.bits`, LSB = 0) as a 1-bit `WaveSignal`.
    pub fn slice_bit(&self, bit_index: u32) -> Option<WaveSignal> {
        if !self.can_expand_bits() || bit_index >= self.bits {
            return None;
        }
        let bit_pos = bit_index as usize;
        let raw = self.transitions.raw_view();
        let mut transitions = Vec::new();
        for i in 0..raw.len() {
            let Some(bit) = raw.bit_at(i, bit_pos) else {
                continue;
            };
            let val = SignalValueKind::Bit(bit);
            if transitions
                .last()
                .is_some_and(|prev: &Transition| prev.value == val)
            {
                continue;
            }
            if let Some(time_ps) = raw.time_at(i) {
                transitions.push(Transition {
                    time_ps,
                    value: val,
                });
            }
        }
        Some(WaveSignal {
            id: format!("{}/[{bit_index}]", self.id),
            name: format!("{}[{bit_index}]", self.name),
            full_path: format!("{}[{bit_index}]", self.full_path),
            bits: 1,
            signed: false,
            role: self.role,
            is_clock: false,
            default_radix: ValueRadix::Binary,
            transitions: WaveTransitions::from_vec(transitions),
            children: Vec::new(),
        })
    }

    /// Lazily expands a multi-bit vector into individual 1-bit signals (`[0]`..`[bits - 1]`)
    /// in a single pass over transitions.
    pub fn expand_bits(&self) -> Vec<WaveSignal> {
        if !self.can_expand_bits() {
            return Vec::new();
        }
        let width = self.bits as usize;
        let mut per_bit: Vec<Vec<Transition>> = vec![Vec::new(); width];
        for transition in &self.transitions {
            match &transition.value {
                SignalValueKind::U64 { value, .. } => {
                    for (bit_pos, out) in per_bit.iter_mut().enumerate() {
                        let bit = if bit_pos < 64 && ((value >> bit_pos) & 1) != 0 {
                            BitState::One
                        } else {
                            BitState::Zero
                        };
                        let val = SignalValueKind::Bit(bit);
                        if out.last().is_some_and(|prev| prev.value == val) {
                            continue;
                        }
                        out.push(Transition {
                            time_ps: transition.time_ps,
                            value: val,
                        });
                    }
                }
                SignalValueKind::Bits(bits) => {
                    for (bit_pos, out) in per_bit.iter_mut().enumerate() {
                        let val = SignalValueKind::Bit(bits.bit_at(bit_pos));
                        if out.last().is_some_and(|prev| prev.value == val) {
                            continue;
                        }
                        out.push(Transition {
                            time_ps: transition.time_ps,
                            value: val,
                        });
                    }
                }
                _ => continue,
            }
        }
        per_bit
            .into_iter()
            .enumerate()
            .map(|(bit_index, transitions)| WaveSignal {
                id: format!("{}/[{bit_index}]", self.id),
                name: format!("{}[{bit_index}]", self.name),
                full_path: format!("{}[{bit_index}]", self.full_path),
                bits: 1,
                signed: false,
                role: self.role,
                is_clock: false,
                default_radix: ValueRadix::Binary,
                transitions: WaveTransitions::from_vec(transitions),
                children: Vec::new(),
            })
            .collect()
    }
}

/// A collapsible group of signals (Ports, Internal, or a Submodule scope).
#[derive(Clone, Debug)]
pub struct WaveGroup {
    pub id: String,
    pub label: String,
    pub default_expanded: bool,
    pub signals: Vec<WaveSignal>,
    pub subgroups: Vec<WaveGroup>,
}

/// Hardware debugger trigger timestamp marker rendered on the waveform timeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerMarker {
    pub time_ps: u64,
    pub label: Option<String>,
}

/// Hardware debugger streaming FIFO overflow interval where capture samples were dropped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverflowGap {
    pub start_time_ps: u64,
    pub end_time_ps: u64,
    pub dropped_cycles: u64,
}

/// Builds the trailing [`OverflowGap`] marker for a hardware capture when cycles were dropped.
pub fn hardware_overflow_gap(
    end_time_ps: u64,
    clock_period_ps: u64,
    dropped_cycles: u64,
) -> Vec<OverflowGap> {
    if dropped_cycles == 0 {
        return Vec::new();
    }
    let period = clock_period_ps.max(1);
    let end_ps = end_time_ps.max(period);
    vec![OverflowGap {
        start_time_ps: end_ps.saturating_sub(period),
        end_time_ps: end_ps,
        dropped_cycles,
    }]
}

/// Signal metadata used when mapping raw hardware debugger samples into a [`LoadedWaveform`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HardwareSignalSpec {
    pub name: String,
    pub full_path: String,
    pub lsb: usize,
    pub width: u32,
    pub signed: bool,
    pub default_radix: ValueRadix,
}

/// Extracts a signal value `[lsb .. lsb + width)` from packed little-endian `u32` probe words
/// without allocating for all `<= 64`-bit signals.
#[inline]
pub fn extract_hardware_signal_value(words: &[u32], lsb: usize, width: u32) -> SignalValueKind {
    let width_u32 = width.max(1);
    let width_usize = width_u32 as usize;
    if width_usize <= 1 {
        let bit = words
            .get(lsb / 32)
            .is_some_and(|w| ((w >> (lsb % 32)) & 1) != 0);
        return SignalValueKind::Bit(if bit { BitState::One } else { BitState::Zero });
    }
    if width_usize <= 64 {
        let mut val = 0u64;
        let mut remaining = width_usize;
        let mut src_bit = lsb;
        let mut dst_bit = 0usize;
        while remaining > 0 {
            let word_idx = src_bit / 32;
            let bit_off = src_bit % 32;
            let take = remaining.min(32 - bit_off);
            let word = words.get(word_idx).copied().unwrap_or(0);
            let chunk = if take == 32 {
                u64::from(word)
            } else {
                u64::from((word >> bit_off) & ((1u32 << take) - 1))
            };
            val |= chunk << dst_bit;
            src_bit += take;
            dst_bit += take;
            remaining -= take;
        }
        return SignalValueKind::U64 {
            value: val,
            width: width_usize as u8,
        };
    }

    let mut data = vec![0u8; packed_byte_len(width_u32)];
    for bit_i in 0..width_usize {
        let abs_bit = lsb + bit_i;
        let bit = words
            .get(abs_bit / 32)
            .is_some_and(|w| ((w >> (abs_bit % 32)) & 1) != 0);
        if bit {
            data[bit_i >> 2] |= 1u8 << ((bit_i & 3) * 2);
        }
    }
    SignalValueKind::Bits(PackedBits::from_packed_vec(width_u32, data))
}

/// Constructs an all-unknown (`X`) [`SignalValueKind`] for the given signal bit width.
pub(crate) fn unknown_signal_value(width: u32) -> SignalValueKind {
    if width <= 1 {
        SignalValueKind::Bit(BitState::X)
    } else {
        SignalValueKind::Bits(PackedBits::from_bit_str(&"X".repeat(width as usize)))
    }
}

/// Parsed, Lucid-mapped waveform ready for GUI rendering (from simulation traces or hardware captures).
#[derive(Clone, Debug)]
pub struct LoadedWaveform {
    pub start_time_ps: u64,
    /// Exclusive upper-bound timestamp of the waveform timeline in picoseconds.
    /// For rolling streaming captures with a non-zero `start_time_ps`, use
    /// [`Self::duration_ps`] to get the elapsed window span (`end_time_ps - start_time_ps`).
    pub end_time_ps: u64,
    pub clock_period_ps: Option<u64>,
    pub clock_rising_edges_ps: Vec<u64>,
    pub groups: Vec<WaveGroup>,
    pub trigger_marker: Option<TriggerMarker>,
    pub overflow_gaps: Vec<OverflowGap>,
}

impl LoadedWaveform {
    /// Returns the total timeline span (`end_time_ps - start_time_ps`) in picoseconds.
    #[inline]
    pub fn duration_ps(&self) -> u64 {
        self.end_time_ps.saturating_sub(self.start_time_ps)
    }

    /// Builds a [`LoadedWaveform`] directly from pre-populated signal groups
    /// (for example, live samples captured by an on-chip debugger).
    pub fn from_groups(end_time_ps: u64, mut groups: Vec<WaveGroup>) -> Self {
        let mut clock_period_ps = None;
        let mut clock_rising_edges_ps = Vec::new();
        if let Some(primary) = find_primary_clock(&groups) {
            clock_period_ps = detect_clock_period_ps(&primary.transitions);
            clock_rising_edges_ps = extract_rising_edges(&primary.transitions);
        }
        groups.retain(|group| !group_is_empty(group));
        Self {
            start_time_ps: 0,
            end_time_ps: end_time_ps.max(1),
            clock_period_ps,
            clock_rising_edges_ps,
            groups,
            trigger_marker: None,
            overflow_gaps: Vec::new(),
        }
    }

    /// Converts sparse or dense hardware debugger samples (`(cycle_index, bit_words)`)
    /// directly into a [`LoadedWaveform`] using change-only [`Transition`] lists.
    pub fn from_hardware_capture(
        signals: &[HardwareSignalSpec],
        samples: &[(u64, &[u32])],
        clock_period_ps: u64,
        trigger_cycle: Option<u64>,
        overflow_gaps: Vec<OverflowGap>,
    ) -> Self {
        let period = clock_period_ps.max(1);
        if samples.is_empty() || signals.is_empty() {
            return Self {
                start_time_ps: 0,
                end_time_ps: period,
                clock_period_ps: Some(period),
                clock_rising_edges_ps: Vec::new(),
                groups: Vec::new(),
                trigger_marker: None,
                overflow_gaps,
            };
        }

        let is_sorted = samples.windows(2).all(|w| w[0].0 <= w[1].0);
        let mut sorted_storage: Vec<(u64, &[u32])> = Vec::new();
        let ordered: &[(u64, &[u32])] = if is_sorted {
            samples
        } else {
            sorted_storage.extend_from_slice(samples);
            sorted_storage.sort_by_key(|&(c, _)| c);
            &sorted_storage
        };

        let first_cycle = ordered.first().map_or(0, |(c, _)| *c);
        let last_cycle = ordered.last().map_or(first_cycle, |(c, _)| *c);
        let max_gap_end = overflow_gaps
            .iter()
            .map(|g| g.end_time_ps)
            .max()
            .unwrap_or(0);
        let cycle_span = last_cycle.saturating_sub(first_cycle);
        let end_time_ps = cycle_span
            .saturating_add(1)
            .saturating_mul(period)
            .max(max_gap_end)
            .max(period);

        // Sort valid non-empty gaps chronologically so we can inject unknown `X` intervals
        // in a single pass without losing resumed values that match pre-drop values.
        let mut sorted_gaps: Vec<&OverflowGap> = overflow_gaps
            .iter()
            .filter(|g| g.end_time_ps > g.start_time_ps)
            .collect();
        sorted_gaps.sort_by_key(|g| g.start_time_ps);

        let mut wave_signals = Vec::with_capacity(signals.len());
        for spec in signals {
            let x_value = unknown_signal_value(spec.width);
            let mut transitions: Vec<Transition> = Vec::new();
            let mut gap_idx = 0usize;
            let mut last_real_value: Option<SignalValueKind> = None;

            for &(cycle, words) in ordered {
                let time_ps = cycle.saturating_sub(first_cycle).saturating_mul(period);
                while gap_idx < sorted_gaps.len() && sorted_gaps[gap_idx].start_time_ps <= time_ps {
                    let g = sorted_gaps[gap_idx];
                    // Only inject `X` if this gap starts strictly before the sample at `time_ps`;
                    // a sample sitting at `g.start_time_ps` overwrites it below cleanly.
                    push_dedup_transition(&mut transitions, g.start_time_ps, x_value.clone(), None);
                    if g.end_time_ps < time_ps
                        && let Some(prev) = last_real_value.clone()
                    {
                        push_dedup_transition(&mut transitions, g.end_time_ps, prev, None);
                    }
                    gap_idx += 1;
                }

                let value = extract_hardware_signal_value(words, spec.lsb, spec.width);
                last_real_value = Some(value.clone());
                push_dedup_transition(&mut transitions, time_ps, value, None);
            }

            while gap_idx < sorted_gaps.len() {
                let g = sorted_gaps[gap_idx];
                push_dedup_transition(&mut transitions, g.start_time_ps, x_value.clone(), None);
                gap_idx += 1;
            }

            wave_signals.push(WaveSignal {
                id: format!("hw_{}_{}", spec.lsb, spec.full_path),
                name: spec.name.clone(),
                full_path: spec.full_path.clone(),
                bits: spec.width.max(1),
                signed: spec.signed,
                role: SignalRole::Internal,
                is_clock: false,
                default_radix: spec.default_radix,
                transitions: WaveTransitions::from_vec(transitions),
                children: Vec::new(),
            });
        }

        let total_cycles = end_time_ps / period;
        let rising_edges = if total_cycles <= 65_536 {
            (0..total_cycles)
                .map(|c| c.saturating_mul(period))
                .collect()
        } else {
            Vec::new()
        };

        let trigger_marker = trigger_cycle
            .filter(|&tc| tc >= first_cycle && tc <= last_cycle)
            .map(|tc| TriggerMarker {
                time_ps: tc.saturating_sub(first_cycle).saturating_mul(period),
                label: Some("Trigger".to_owned()),
            });

        let group = WaveGroup {
            id: "hw_debugger".to_owned(),
            label: "Hardware Probes".to_owned(),
            default_expanded: true,
            signals: wave_signals,
            subgroups: Vec::new(),
        };

        let mut groups = vec![group];
        groups.retain(|g| !group_is_empty(g));
        Self {
            start_time_ps: 0,
            end_time_ps,
            clock_period_ps: Some(period),
            clock_rising_edges_ps: rising_edges,
            groups,
            trigger_marker,
            overflow_gaps,
        }
    }
}

/// Formats a timestamp in picoseconds into concise, readable engineering units.
pub fn format_time_ps(ps: u64) -> String {
    if ps == 0 {
        return "0 ns".to_owned();
    }
    if ps < 1_000 {
        format!("{ps} ps")
    } else if ps < 1_000_000 {
        format_scaled(ps, 1_000, "ns")
    } else if ps < 1_000_000_000 {
        format_scaled(ps, 1_000_000, "µs")
    } else if ps < 1_000_000_000_000 {
        format_scaled(ps, 1_000_000_000, "ms")
    } else {
        format_scaled(ps, 1_000_000_000_000, "s")
    }
}

fn format_scaled(value: u64, divisor: u64, unit: &str) -> String {
    if value.is_multiple_of(divisor) {
        format!("{} {unit}", value / divisor)
    } else {
        let scaled = value as f64 / divisor as f64;
        let text = format!("{scaled:.3}");
        let trimmed = text.trim_end_matches('0').trim_end_matches('.');
        format!("{trimmed} {unit}")
    }
}
