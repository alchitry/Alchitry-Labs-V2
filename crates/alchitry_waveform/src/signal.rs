use serde::{Deserialize, Serialize};

use crate::{
    loader::{detect_clock_period_ps, extract_rising_edges, find_primary_clock, group_is_empty},
    packed_bits::{BitState, PackedBits, packed_byte_len},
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
    pub role: SignalRole,
    pub is_clock: bool,
    pub is_static: bool,
    pub default_radix: ValueRadix,
    pub transitions: WaveTransitions,
    pub children: Vec<WaveSignal>,
}

impl WaveSignal {
    /// Returns the value active at `time_ps`, if any transition occurred at or before it.
    pub fn value_at(&self, time_ps: u64) -> Option<SignalValueKind> {
        let idx = self.transitions.partition_point_time_le(time_ps);
        idx.checked_sub(1)
            .and_then(|i| self.transitions.value_at_index(i))
    }

    /// Returns the previous transition strictly before `time_ps`.
    pub fn prev_edge(&self, time_ps: u64) -> Option<u64> {
        let idx = self.transitions.partition_point_time_lt(time_ps);
        if !self.transitions.is_slice() {
            return idx.checked_sub(1).and_then(|i| self.transitions.time_at(i));
        }
        if idx == 0 {
            return None;
        }
        for i in (0..idx).rev() {
            if i == 0 {
                return self.transitions.time_at(0);
            }
            if self.transitions.value_at_index(i) != self.transitions.value_at_index(i - 1) {
                return self.transitions.time_at(i);
            }
        }
        None
    }

    /// Returns the next transition strictly after `time_ps`.
    pub fn next_edge(&self, time_ps: u64) -> Option<u64> {
        let idx = self.transitions.partition_point_time_le(time_ps);
        if !self.transitions.is_slice() {
            return self.transitions.time_at(idx);
        }
        let mut prev_val = idx
            .checked_sub(1)
            .and_then(|i| self.transitions.value_at_index(i));
        let len = self.transitions.len();
        for i in idx..len {
            let cur_val = self.transitions.value_at_index(i);
            if cur_val != prev_val {
                return self.transitions.time_at(i);
            }
            prev_val = cur_val;
        }
        None
    }

    /// Returns the previous transition strictly before `time_ps` where bit `bit_index` changed value,
    /// without materializing an expanded 1-bit signal.
    pub fn prev_bit_edge(&self, time_ps: u64, bit_index: u32) -> Option<u64> {
        let bit_pos = bit_index as usize;
        let idx = self.transitions.partition_point_time_lt(time_ps);
        if idx == 0 {
            return None;
        }
        // Scan backward to find a transition where bit `bit_pos` differs from its immediate predecessor.
        for i in (0..idx).rev() {
            let cur_bit = self.transitions.bit_at(i, bit_pos)?;
            if i == 0 {
                return self.transitions.time_at(0);
            }
            let prev_bit = self.transitions.bit_at(i - 1, bit_pos)?;
            if cur_bit != prev_bit {
                return self.transitions.time_at(i);
            }
        }
        None
    }

    /// Returns the next transition strictly after `time_ps` where bit `bit_index` changed value,
    /// without materializing an expanded 1-bit signal.
    pub fn next_bit_edge(&self, time_ps: u64, bit_index: u32) -> Option<u64> {
        let bit_pos = bit_index as usize;
        let idx = self.transitions.partition_point_time_le(time_ps);
        let mut prev_bit = idx
            .checked_sub(1)
            .and_then(|i| self.transitions.bit_at(i, bit_pos));
        for i in idx..self.transitions.len() {
            let cur_bit = self.transitions.bit_at(i, bit_pos)?;
            if prev_bit != Some(cur_bit) {
                return self.transitions.time_at(i);
            }
            prev_bit = Some(cur_bit);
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
        let idx = self.transitions.partition_point_time_lt(time_ps);
        self.transitions
            .iter_range(0..idx)
            .rev()
            .find(|transition| transition.value.matches_query(query, self.signed))
            .map(|transition| transition.time_ps)
    }

    /// Returns the next transition strictly after `time_ps` matching `query`.
    pub fn next_value_match(&self, time_ps: u64, query: &ValueSearchQuery) -> Option<u64> {
        let idx = self.transitions.partition_point_time_le(time_ps);
        self.transitions
            .iter_range(idx..self.transitions.len())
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

    /// Returns `(min, max)` numeric range across all resolvable transitions (for Analog view) in O(1).
    #[inline]
    pub fn numeric_range(&self) -> Option<(f64, f64)> {
        self.numeric_range_signed(self.signed)
    }

    /// Returns `true` if this signal never changes value (0 or 1 distinct values).
    ///
    /// For lazily loaded signals and zero-copy bit slices, computes exact staticness on demand.
    #[inline]
    pub fn is_static(&self) -> bool {
        if self.transitions.is_lazy() || self.transitions.is_slice() {
            self.transitions.is_static_series()
        } else {
            self.is_static
        }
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
            .value_at_index(0)
            .is_none_or(|v| !matches!(v, SignalValueKind::Real(_) | SignalValueKind::Text(_)))
    }

    /// Extracts a single bit (`bit_index` in `0..self.bits`, LSB = 0) as a 1-bit `WaveSignal`.
    pub fn slice_bit(&self, bit_index: u32) -> Option<WaveSignal> {
        if !self.can_expand_bits() || bit_index >= self.bits {
            return None;
        }
        let bit_pos = bit_index as usize;
        let mut transitions = Vec::new();
        for i in 0..self.transitions.len() {
            let Some(bit) = self.transitions.bit_at(i, bit_pos) else {
                continue;
            };
            let val = SignalValueKind::Bit(bit);
            if transitions
                .last()
                .is_some_and(|prev: &Transition| prev.value == val)
            {
                continue;
            }
            if let Some(time_ps) = self.transitions.time_at(i) {
                transitions.push(Transition {
                    time_ps,
                    value: val,
                });
            }
        }
        let is_static = transitions.len() <= 1;
        Some(WaveSignal {
            id: format!("{}/[{bit_index}]", self.id),
            name: format!("{}[{bit_index}]", self.name),
            full_path: format!("{}[{bit_index}]", self.full_path),
            bits: 1,
            signed: false,
            role: self.role,
            is_clock: false,
            is_static,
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
            .map(|(bit_index, transitions)| {
                let is_static = transitions.len() <= 1;
                WaveSignal {
                    id: format!("{}/[{bit_index}]", self.id),
                    name: format!("{}[{bit_index}]", self.name),
                    full_path: format!("{}[{bit_index}]", self.full_path),
                    bits: 1,
                    signed: false,
                    role: self.role,
                    is_clock: false,
                    is_static,
                    default_radix: ValueRadix::Binary,
                    transitions: WaveTransitions::from_vec(transitions),
                    children: Vec::new(),
                }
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
    pub dropped_cycles: u32,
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

/// Parsed, Lucid-mapped waveform ready for GUI rendering (from simulation traces or hardware captures).
#[derive(Clone, Debug)]
pub struct LoadedWaveform {
    pub start_time_ps: u64,
    pub duration_ps: u64,
    pub clock_period_ps: Option<u64>,
    pub clock_rising_edges_ps: Vec<u64>,
    pub groups: Vec<WaveGroup>,
    pub trigger_marker: Option<TriggerMarker>,
    pub overflow_gaps: Vec<OverflowGap>,
}

impl LoadedWaveform {
    /// Builds a [`LoadedWaveform`] directly from pre-populated signal groups
    /// (for example, live samples captured by an on-chip debugger).
    pub fn from_groups(duration_ps: u64, mut groups: Vec<WaveGroup>) -> Self {
        let mut clock_period_ps = None;
        let mut clock_rising_edges_ps = Vec::new();
        if let Some(primary) = find_primary_clock(&groups) {
            clock_period_ps = detect_clock_period_ps(&primary.transitions);
            clock_rising_edges_ps = extract_rising_edges(&primary.transitions);
        }
        groups.retain(|group| !group_is_empty(group));
        Self {
            start_time_ps: 0,
            duration_ps: duration_ps.max(1),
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
                duration_ps: period,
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
        let cycle_span = last_cycle.saturating_sub(first_cycle);
        let duration_ps = cycle_span
            .saturating_add(1)
            .saturating_mul(period)
            .max(period);

        let mut wave_signals = Vec::with_capacity(signals.len());
        for spec in signals {
            let mut transitions: Vec<Transition> = Vec::new();
            for &(cycle, words) in ordered {
                let time_ps = cycle.saturating_sub(first_cycle).saturating_mul(period);
                let value = extract_hardware_signal_value(words, spec.lsb, spec.width);
                if let Some(last) = transitions.last_mut()
                    && last.time_ps == time_ps
                {
                    last.value = value;
                    if transitions.len() >= 2
                        && transitions[transitions.len() - 2].value
                            == transitions[transitions.len() - 1].value
                    {
                        transitions.pop();
                    }
                } else if transitions.last().is_none_or(|prev| prev.value != value) {
                    transitions.push(Transition { time_ps, value });
                }
            }
            let is_static = transitions.len() <= 1;
            wave_signals.push(WaveSignal {
                id: format!("hw_{}_{}", spec.lsb, spec.full_path),
                name: spec.name.clone(),
                full_path: spec.full_path.clone(),
                bits: spec.width.max(1),
                signed: spec.signed,
                role: SignalRole::Internal,
                is_clock: false,
                is_static,
                default_radix: spec.default_radix,
                transitions: WaveTransitions::from_vec(transitions),
                children: Vec::new(),
            });
        }

        let rising_edges = if cycle_span <= 65_535 {
            (0..=cycle_span).map(|c| c.saturating_mul(period)).collect()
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
            duration_ps,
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
