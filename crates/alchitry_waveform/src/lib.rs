use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use lucid_sv::{NameMap, SignalName};
use num_bigint::{BigInt, BigUint, Sign};
use serde::{Deserialize, Serialize};
use wellen::{
    Hierarchy, Scope, ScopeRef, Signal, SignalRef, SignalValueRef, TimescaleUnit, VarDirection,
    VarRef,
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

/// Display format for multi-bit waveform signals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueRadix {
    Hex,
    UnsignedDec,
    SignedDec,
    Binary,
    Ascii,
    Analog,
    Enum,
}

impl ValueRadix {
    pub const ALL: &'static [Self] = &[
        Self::Hex,
        Self::UnsignedDec,
        Self::SignedDec,
        Self::Binary,
        Self::Ascii,
        Self::Analog,
        Self::Enum,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Hex => "Hex",
            Self::UnsignedDec => "Dec",
            Self::SignedDec => "Signed",
            Self::Binary => "Bin",
            Self::Ascii => "ASCII",
            Self::Analog => "Analog",
            Self::Enum => "Enum",
        }
    }
}

/// Mapping from integer state encodings to human-readable FSM/enum state names.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumStateTable {
    pub enum_name: String,
    pub states: Vec<(u64, String)>,
}

impl EnumStateTable {
    pub fn new(enum_name: impl Into<String>, states: Vec<(u64, String)>) -> Self {
        Self {
            enum_name: enum_name.into(),
            states,
        }
    }

    /// Returns the state name corresponding to integer `value`, if present.
    pub fn decode(&self, value: u64) -> Option<&str> {
        self.states
            .iter()
            .find(|(encoded, _)| *encoded == value)
            .map(|(_, name)| name.as_str())
    }

    /// Decodes a two-state waveform signal value into its state name, if present.
    pub fn decode_value(&self, value: &SignalValueKind) -> Option<&str> {
        value.to_u64().and_then(|encoded| self.decode(encoded))
    }

    /// Resolves a state name (optionally prefixed with `EnumName.`) to its encoded integer value.
    pub fn lookup_name(&self, query: &str) -> Option<u64> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return None;
        }
        let candidate = trimmed
            .rsplit_once('.')
            .filter(|(prefix, _)| {
                self.enum_name.is_empty() || prefix.eq_ignore_ascii_case(&self.enum_name)
            })
            .map(|(_, member)| member)
            .unwrap_or(trimmed);

        // Prefer exact case-sensitive match before case-insensitive fallback.
        self.states
            .iter()
            .find(|(_, name)| name == candidate)
            .or_else(|| {
                self.states
                    .iter()
                    .find(|(_, name)| name.eq_ignore_ascii_case(candidate))
            })
            .map(|(encoded, _)| *encoded)
    }
}

/// Parsed query for searching matching transitions on a waveform signal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValueSearchQuery {
    /// Unsigned integer match (from hex, binary, unsigned decimal, or decoded FSM state name).
    Unsigned(BigUint),
    /// Signed integer match (from negative decimal, e.g. `-5`).
    Signed(BigInt),
    /// Four-state logic match (`0`, `1`, `X`, `Z`).
    FourState(BitState),
    /// Explicit lowercase bit-pattern containing `0`/`1`/`x`/`z` (e.g. `0b10x1`).
    BitPattern(String),
    /// Case-insensitive text match (for string signals or unmatched identifiers).
    Text(String),
}

/// Parses a user value search string (hex `0x..`, binary `0b..`, decimal, signed decimal,
/// `0`/`1`/`X`/`Z`, or an FSM/enum state name) into a [`ValueSearchQuery`].
pub fn parse_value_query(
    input: &str,
    enum_table: Option<&EnumStateTable>,
) -> Option<ValueSearchQuery> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(table) = enum_table
        && let Some(encoded) = table.lookup_name(trimmed)
    {
        return Some(ValueSearchQuery::Unsigned(BigUint::from(encoded)));
    }

    if trimmed.eq_ignore_ascii_case("x") {
        return Some(ValueSearchQuery::FourState(BitState::X));
    }
    if trimmed.eq_ignore_ascii_case("z") {
        return Some(ValueSearchQuery::FourState(BitState::Z));
    }

    if let Some(hex_raw) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        let clean: String = hex_raw.chars().filter(|&ch| ch != '_').collect();
        if !clean.is_empty() {
            if let Some(val) = BigUint::parse_bytes(clean.as_bytes(), 16) {
                return Some(ValueSearchQuery::Unsigned(val));
            }
            if clean
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || matches!(b, b'x' | b'X' | b'z' | b'Z'))
            {
                let mut pattern = String::with_capacity(clean.len() * 4);
                for ch in clean.chars() {
                    match ch.to_ascii_lowercase() {
                        'x' => pattern.push_str("xxxx"),
                        'z' => pattern.push_str("zzzz"),
                        digit => {
                            let val = digit.to_digit(16).unwrap_or(0);
                            pattern.push_str(&format!("{val:04b}"));
                        }
                    }
                }
                return Some(ValueSearchQuery::BitPattern(pattern));
            }
        }
    }

    if let Some(bin_raw) = trimmed
        .strip_prefix("0b")
        .or_else(|| trimmed.strip_prefix("0B"))
    {
        let clean: String = bin_raw.chars().filter(|&ch| ch != '_').collect();
        if !clean.is_empty() {
            if clean.bytes().all(|b| matches!(b, b'0' | b'1'))
                && let Some(val) = BigUint::parse_bytes(clean.as_bytes(), 2)
            {
                return Some(ValueSearchQuery::Unsigned(val));
            }
            if clean
                .bytes()
                .all(|b| matches!(b, b'0' | b'1' | b'x' | b'X' | b'z' | b'Z'))
            {
                return Some(ValueSearchQuery::BitPattern(clean.to_ascii_lowercase()));
            }
        }
    }

    if let Some(neg_digits) = trimmed.strip_prefix('-') {
        let clean: String = neg_digits.chars().filter(|&ch| ch != '_').collect();
        if !clean.is_empty() && clean.bytes().all(|b| b.is_ascii_digit()) {
            let signed_str = format!("-{clean}");
            if let Some(val) = BigInt::parse_bytes(signed_str.as_bytes(), 10) {
                return Some(ValueSearchQuery::Signed(val));
            }
        }
    }

    let dec_clean: String = trimmed.chars().filter(|&ch| ch != '_').collect();
    if !dec_clean.is_empty()
        && dec_clean.bytes().all(|b| b.is_ascii_digit())
        && let Some(val) = BigUint::parse_bytes(dec_clean.as_bytes(), 10)
    {
        return Some(ValueSearchQuery::Unsigned(val));
    }

    Some(ValueSearchQuery::Text(trimmed.to_owned()))
}

/// Single-bit 4-state logic level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitState {
    Zero,
    One,
    X,
    Z,
}

impl BitState {
    pub fn from_char(ch: char) -> Self {
        match ch {
            '0' | 'l' | 'L' => Self::Zero,
            '1' | 'h' | 'H' => Self::One,
            'z' | 'Z' => Self::Z,
            _ => Self::X,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zero => "0",
            Self::One => "1",
            Self::X => "X",
            Self::Z => "Z",
        }
    }
}

/// Decoded value of a signal at a point in time.
#[derive(Clone, Debug, PartialEq)]
pub enum SignalValueKind {
    Bit(BitState),
    /// MSB-first lowercase bit string (`0`, `1`, `x`, `z`).
    Bits(String),
    Real(f64),
    Text(String),
}

impl SignalValueKind {
    pub fn has_x(&self) -> bool {
        match self {
            Self::Bit(BitState::X) => true,
            Self::Bits(bits) => bits.bytes().any(|b| !matches!(b, b'0' | b'1' | b'z')),
            _ => false,
        }
    }

    pub fn is_all_z(&self) -> bool {
        match self {
            Self::Bit(BitState::Z) => true,
            Self::Bits(bits) => !bits.is_empty() && bits.bytes().all(|b| b == b'z'),
            _ => false,
        }
    }

    pub fn has_z(&self) -> bool {
        match self {
            Self::Bit(BitState::Z) => true,
            Self::Bits(bits) => bits.bytes().any(|b| b == b'z'),
            _ => false,
        }
    }

    pub fn is_two_state(&self) -> bool {
        match self {
            Self::Bit(BitState::Zero | BitState::One) => true,
            Self::Bits(bits) => bits.bytes().all(|b| matches!(b, b'0' | b'1')),
            Self::Real(_) => true,
            _ => false,
        }
    }

    pub fn to_u64(&self) -> Option<u64> {
        match self {
            Self::Bit(BitState::Zero) => Some(0),
            Self::Bit(BitState::One) => Some(1),
            Self::Bits(bits) => {
                if bits.is_empty() || !bits.bytes().all(|b| matches!(b, b'0' | b'1')) {
                    return None;
                }
                let trimmed = bits.trim_start_matches('0');
                if trimmed.is_empty() {
                    Some(0)
                } else if trimmed.len() <= 64 {
                    u64::from_str_radix(trimmed, 2).ok()
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn to_f64(&self, signed: bool) -> Option<f64> {
        match self {
            Self::Bit(BitState::Zero) => Some(0.0),
            Self::Bit(BitState::One) => Some(if signed { -1.0 } else { 1.0 }),
            Self::Real(v) => Some(*v),
            Self::Bits(bits) => {
                if !bits.bytes().all(|b| matches!(b, b'0' | b'1')) || bits.is_empty() {
                    return None;
                }
                if signed {
                    let val = parse_signed_bigint(bits)?;
                    val.to_string().parse::<f64>().ok()
                } else {
                    let val = BigUint::parse_bytes(bits.as_bytes(), 2)?;
                    val.to_string().parse::<f64>().ok()
                }
            }
            _ => None,
        }
    }

    /// Formats this value cleanly for waveform capsules and the live value column.
    pub fn format(&self, radix: ValueRadix, signed: bool) -> String {
        match self {
            Self::Bit(bit) => bit.as_str().to_owned(),
            Self::Real(value) => format!("{value:.4}"),
            Self::Text(text) => text.clone(),
            Self::Bits(bits) => format_bits(bits, radix, signed),
        }
    }

    /// Formats this value, decoding enum/FSM state names when `radix == ValueRadix::Enum`
    /// and a matching [`EnumStateTable`] entry exists.
    pub fn format_with_enum(
        &self,
        radix: ValueRadix,
        signed: bool,
        enum_table: Option<&EnumStateTable>,
    ) -> String {
        if radix == ValueRadix::Enum
            && let Some(table) = enum_table
            && let Some(state_name) = table.decode_value(self)
        {
            return state_name.to_owned();
        }
        self.format(radix, signed)
    }

    /// Returns whether this value matches a parsed [`ValueSearchQuery`].
    pub fn matches_query(&self, query: &ValueSearchQuery, signed: bool) -> bool {
        match query {
            ValueSearchQuery::Unsigned(target) => match self {
                Self::Bit(BitState::Zero) => *target == BigUint::from(0u8),
                Self::Bit(BitState::One) => *target == BigUint::from(1u8),
                Self::Bits(bits) => {
                    if bits.is_empty() || !bits.bytes().all(|b| matches!(b, b'0' | b'1')) {
                        return false;
                    }
                    BigUint::parse_bytes(bits.as_bytes(), 2).as_ref() == Some(target)
                }
                Self::Real(v) => target.to_string().parse::<f64>().ok() == Some(*v),
                Self::Bit(_) | Self::Text(_) => false,
            },
            ValueSearchQuery::Signed(target) => match self {
                Self::Bit(BitState::Zero) => *target == BigInt::from(0),
                Self::Bit(BitState::One) => {
                    if signed {
                        *target == BigInt::from(-1)
                    } else {
                        *target == BigInt::from(1)
                    }
                }
                Self::Bits(bits) => parse_signed_bigint(bits).as_ref() == Some(target),
                Self::Real(v) => target.to_string().parse::<f64>().ok() == Some(*v),
                Self::Bit(_) | Self::Text(_) => false,
            },
            ValueSearchQuery::FourState(bit) => {
                match self {
                    Self::Bit(actual) => actual == bit,
                    Self::Bits(_) => match bit {
                        BitState::X => self.has_x(),
                        BitState::Z => self.is_all_z(),
                        BitState::Zero => self
                            .matches_query(&ValueSearchQuery::Unsigned(BigUint::from(0u8)), signed),
                        BitState::One => self
                            .matches_query(&ValueSearchQuery::Unsigned(BigUint::from(1u8)), signed),
                    },
                    _ => false,
                }
            }
            ValueSearchQuery::BitPattern(pattern) => match self {
                Self::Bit(actual) => {
                    pattern.len() == 1
                        && pattern
                            .chars()
                            .next()
                            .is_some_and(|ch| BitState::from_char(ch) == *actual)
                }
                Self::Bits(bits) => {
                    let width = bits.len().max(pattern.len());
                    normalize_bit_width(bits, width) == normalize_bit_width(pattern, width)
                }
                _ => false,
            },
            ValueSearchQuery::Text(needle) => match self {
                Self::Text(text) => text.eq_ignore_ascii_case(needle),
                _ => false,
            },
        }
    }
}

/// One transition in a signal's timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct Transition {
    pub time_ps: u64,
    pub value: SignalValueKind,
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
    pub transitions: Vec<Transition>,
    pub children: Vec<WaveSignal>,
}

impl WaveSignal {
    /// Returns the value active at `time_ps`, if any transition occurred at or before it.
    pub fn value_at(&self, time_ps: u64) -> Option<&SignalValueKind> {
        let idx = self
            .transitions
            .partition_point(|transition| transition.time_ps <= time_ps);
        idx.checked_sub(1).map(|i| &self.transitions[i].value)
    }

    /// Returns the previous transition strictly before `time_ps`.
    pub fn prev_edge(&self, time_ps: u64) -> Option<u64> {
        let idx = self
            .transitions
            .partition_point(|transition| transition.time_ps < time_ps);
        idx.checked_sub(1).map(|i| self.transitions[i].time_ps)
    }

    /// Returns the next transition strictly after `time_ps`.
    pub fn next_edge(&self, time_ps: u64) -> Option<u64> {
        let idx = self
            .transitions
            .partition_point(|transition| transition.time_ps <= time_ps);
        self.transitions.get(idx).map(|t| t.time_ps)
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
        let idx = self
            .transitions
            .partition_point(|transition| transition.time_ps < time_ps);
        self.transitions[..idx]
            .iter()
            .rev()
            .find(|transition| transition.value.matches_query(query, self.signed))
            .map(|transition| transition.time_ps)
    }

    /// Returns the next transition strictly after `time_ps` matching `query`.
    pub fn next_value_match(&self, time_ps: u64, query: &ValueSearchQuery) -> Option<u64> {
        let idx = self
            .transitions
            .partition_point(|transition| transition.time_ps <= time_ps);
        self.transitions[idx..]
            .iter()
            .find(|transition| transition.value.matches_query(query, self.signed))
            .map(|transition| transition.time_ps)
    }

    /// Returns `(min, max)` numeric range across all resolvable transitions (for Analog view).
    pub fn numeric_range(&self) -> Option<(f64, f64)> {
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        for transition in &self.transitions {
            if let Some(value) = transition.value.to_f64(self.signed)
                && value.is_finite()
            {
                min = min.min(value);
                max = max.max(value);
            }
        }
        if min.is_finite() && max.is_finite() {
            Some((min, max))
        } else {
            None
        }
    }

    /// Returns `true` if this signal is a plain multi-bit vector (no structural
    /// array/struct/DFF children) that can be lazily expanded into individual 1-bit traces.
    pub fn can_expand_bits(&self) -> bool {
        self.bits > 1
            && self.bits <= MAX_EXPANDABLE_BIT_CHILDREN
            && self.children.is_empty()
            && self.transitions.first().is_none_or(|t| {
                !matches!(t.value, SignalValueKind::Real(_) | SignalValueKind::Text(_))
            })
    }

    /// Extracts a single bit (`bit_index` in `0..self.bits`, LSB = 0) as a 1-bit `WaveSignal`.
    pub fn slice_bit(&self, bit_index: u32) -> Option<WaveSignal> {
        if !self.can_expand_bits() || bit_index >= self.bits {
            return None;
        }
        let bit_pos = bit_index as usize;
        let mut transitions = Vec::new();
        for transition in &self.transitions {
            let SignalValueKind::Bits(bits) = &transition.value else {
                continue;
            };
            let bytes = bits.as_bytes();
            let ch = if bit_pos < bytes.len() {
                bytes[bytes.len() - 1 - bit_pos] as char
            } else {
                '0'
            };
            let val = SignalValueKind::Bit(BitState::from_char(ch));
            if transitions
                .last()
                .is_some_and(|prev: &Transition| prev.value == val)
            {
                continue;
            }
            transitions.push(Transition {
                time_ps: transition.time_ps,
                value: val,
            });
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
            transitions,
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
            let SignalValueKind::Bits(bits) = &transition.value else {
                continue;
            };
            let bytes = bits.as_bytes();
            let len = bytes.len();
            for (bit_pos, out) in per_bit.iter_mut().enumerate() {
                let ch = if bit_pos < len {
                    bytes[len - 1 - bit_pos] as char
                } else {
                    '0'
                };
                let val = SignalValueKind::Bit(BitState::from_char(ch));
                if out.last().is_some_and(|prev| prev.value == val) {
                    continue;
                }
                out.push(Transition {
                    time_ps: transition.time_ps,
                    value: val,
                });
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
                    transitions,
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

/// Parsed, Lucid-mapped waveform ready for GUI rendering (from simulation traces or hardware captures).
#[derive(Clone, Debug)]
pub struct LoadedWaveform {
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
                let value = if spec.width <= 1 {
                    let bit = words
                        .get(spec.lsb / 32)
                        .is_some_and(|w| ((w >> (spec.lsb % 32)) & 1) != 0);
                    SignalValueKind::Bit(if bit { BitState::One } else { BitState::Zero })
                } else {
                    let mut bit_str = String::with_capacity(spec.width as usize);
                    for bit_i in (0..spec.width as usize).rev() {
                        let abs_bit = spec.lsb + bit_i;
                        let bit = words
                            .get(abs_bit / 32)
                            .is_some_and(|w| ((w >> (abs_bit % 32)) & 1) != 0);
                        bit_str.push(if bit { '1' } else { '0' });
                    }
                    SignalValueKind::Bits(bit_str)
                };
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
                transitions,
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
            duration_ps,
            clock_period_ps: Some(period),
            clock_rising_edges_ps: rising_edges,
            groups,
            trigger_marker,
            overflow_gaps,
        }
    }
}

/// Options for loading and mapping a waveform file.
#[derive(Clone, Debug, Default)]
pub struct WaveformLoadOptions<'a> {
    pub style: ScopeStyle,
    pub target_module: Option<&'a str>,
    pub ports: &'a [PortShape],
    pub name_map: Option<&'a NameMap>,
    pub sim_time_ps_hint: u64,
}

const MAX_EXPANDED_ARRAY_ELEMS: u32 = 32;

/// Loads an FST or VCD waveform from disk and maps signals to Lucid names and structured layouts.
pub fn load_waveform(
    path: &Path,
    options: &WaveformLoadOptions<'_>,
) -> Result<LoadedWaveform, String> {
    // wellen::simple::read panics if opening the file fails, so check up front.
    if let Err(error) = std::fs::File::open(path) {
        return Err(format!("failed to read waveform: {error}"));
    }
    let mut wave =
        wellen::simple::read(path).map_err(|error| format!("failed to read waveform: {error}"))?;

    let timescale = wave.hierarchy().timescale();
    let time_table_ps: Vec<u64> = wave
        .time_table()
        .iter()
        .map(|&t| convert_to_ps(t, timescale))
        .collect();
    let table_end_ps = time_table_ps.last().copied().unwrap_or(0);
    let duration_ps = table_end_ps.max(options.sim_time_ps_hint).max(1);

    let root_scope = select_root_scope(wave.hierarchy(), options.target_module)
        .ok_or_else(|| "waveform contains no signal scopes".to_owned())?;

    // Collect all SignalRefs we actually need from the root scope tree and load them in one pass.
    let mut needed_refs = Vec::new();
    let mut seen_refs = HashSet::new();
    collect_scope_signal_refs(
        wave.hierarchy(),
        root_scope,
        &mut needed_refs,
        &mut seen_refs,
    );
    wave.load_signals_multi_threaded(&needed_refs);

    let name_lookup = options.name_map.map(build_name_lookup);

    let groups = build_root_groups(
        &wave,
        root_scope,
        &time_table_ps,
        options,
        name_lookup.as_ref(),
    );

    Ok(LoadedWaveform::from_groups(duration_ps, groups))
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

fn convert_to_ps(raw: u64, timescale: Option<wellen::Timescale>) -> u64 {
    let Some(ts) = timescale else {
        return raw;
    };
    let raw = u128::from(raw);
    let factor = u128::from(ts.factor.max(1));
    let ps = match ts.unit {
        TimescaleUnit::PicoSeconds => raw.saturating_mul(factor),
        TimescaleUnit::NanoSeconds => raw.saturating_mul(factor).saturating_mul(1_000),
        TimescaleUnit::MicroSeconds => raw.saturating_mul(factor).saturating_mul(1_000_000),
        TimescaleUnit::MilliSeconds => raw.saturating_mul(factor).saturating_mul(1_000_000_000),
        TimescaleUnit::Seconds => raw.saturating_mul(factor).saturating_mul(1_000_000_000_000),
        TimescaleUnit::FemtoSeconds => raw.saturating_mul(factor) / 1_000,
        TimescaleUnit::AttoSeconds => raw.saturating_mul(factor) / 1_000_000,
        TimescaleUnit::ZeptoSeconds => raw.saturating_mul(factor) / 1_000_000_000,
        TimescaleUnit::Unknown => raw,
    };
    u64::try_from(ps).unwrap_or(u64::MAX)
}

/// Unwraps synthetic simulator wrapper scopes (`TOP`, `alchitry_sv_dump` -> `tb`) so Icarus and
/// Verilator present the exact same user module hierarchy.
fn select_root_scope(hierarchy: &Hierarchy, target_module: Option<&str>) -> Option<ScopeRef> {
    let top_scopes: Vec<ScopeRef> = hierarchy.scopes().collect();
    if top_scopes.is_empty() {
        return None;
    }

    // Prefer a scope that matches target_module directly (ignoring `glbl` / `alchitry_sv_dump`).
    if let Some(target) = target_module {
        for &scope_ref in &top_scopes {
            let scope = &hierarchy[scope_ref];
            let name = scope.name(hierarchy);
            if name == target {
                return Some(unwrap_synthetic_scope(hierarchy, scope_ref, target_module));
            }
        }
    }

    // Pick first non-helper top scope (skip `glbl` if there's another module).
    let chosen = top_scopes
        .iter()
        .copied()
        .find(|&scope_ref| {
            let name = hierarchy[scope_ref].name(hierarchy);
            name != "glbl" && name != "$unit"
        })
        .unwrap_or(top_scopes[0]);

    Some(unwrap_synthetic_scope(hierarchy, chosen, target_module))
}

fn unwrap_synthetic_scope(
    hierarchy: &Hierarchy,
    mut scope_ref: ScopeRef,
    target_module: Option<&str>,
) -> ScopeRef {
    for _ in 0..4 {
        let scope = &hierarchy[scope_ref];
        let name = scope.name(hierarchy);
        let children: Vec<ScopeRef> = scope.scopes(hierarchy).collect();
        if name == "TOP" {
            let non_helper: Vec<ScopeRef> = children
                .iter()
                .copied()
                .filter(|&child| {
                    let child_name = hierarchy[child].name(hierarchy);
                    child_name != "glbl" && child_name != "$unit"
                })
                .collect();
            if let Some(target) = target_module
                && let Some(&matched) = non_helper
                    .iter()
                    .find(|&&child| hierarchy[child].name(hierarchy) == target)
            {
                scope_ref = matched;
                continue;
            }
            if non_helper.len() == 1 {
                scope_ref = non_helper[0];
                continue;
            }
        }
        if name == "alchitry_sv_dump"
            && let Some(tb) = children
                .iter()
                .copied()
                .find(|&child| hierarchy[child].name(hierarchy) == "tb")
                .or_else(|| children.first().copied())
        {
            scope_ref = tb;
            continue;
        }
        break;
    }
    scope_ref
}

fn collect_scope_signal_refs(
    hierarchy: &Hierarchy,
    scope_ref: ScopeRef,
    out: &mut Vec<SignalRef>,
    seen: &mut HashSet<SignalRef>,
) {
    let scope = &hierarchy[scope_ref];
    for var_ref in scope.vars(hierarchy) {
        let var = &hierarchy[var_ref];
        if is_internal_simulator_var(var.name(hierarchy)) {
            continue;
        }
        let sig_ref = var.signal_ref();
        if seen.insert(sig_ref) {
            out.push(sig_ref);
        }
    }
    for child in scope.scopes(hierarchy) {
        collect_scope_signal_refs(hierarchy, child, out, seen);
    }
}

fn is_internal_simulator_var(name: &str) -> bool {
    name.starts_with("__V") || name.starts_with("_MP_")
}

/// Returns true for compiler-synthesized HLS / Calyx internal nets and pipeline
/// stage registers that should stay hidden unless explicitly mapped to a user
/// Lucid `var` or port in `NameMap`.
fn is_internal_hls_var(name: &str) -> bool {
    name.starts_with("_c_")
        || name.starts_with("_hls_")
        || name.starts_with("_skid_")
        || name.starts_with("_main_")
        || name.starts_with("_pipe_")
        || name.starts_with("_valid")
        || name.starts_with("_core_")
        || name.starts_with("_bo")
        || name.starts_with("_uo")
        || name.starts_with("_mux")
        || name.starts_with("_in_")
        || name.starts_with("_out_")
        || name.starts_with("_v_")
        || is_pipeline_stage_wire(name)
}

fn is_pipeline_stage_wire(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("_s") else {
        return false;
    };
    let Some((digits, _)) = rest.split_once('_') else {
        return false;
    };
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn is_internal_calyx_primitive_component(component: &str) -> bool {
    component.starts_with("std_")
        || component.starts_with("seq_mem_")
        || component.starts_with("alchitry_pipe_")
        || component == "undef"
}

struct ModuleNameLookup<'a> {
    lucid_module: &'a str,
    sv_module: &'a str,
    is_hls: bool,
    by_sv_name: HashMap<&'a str, &'a SignalName>,
}

struct DesignNameLookup<'a> {
    by_module: HashMap<&'a str, ModuleNameLookup<'a>>,
}

fn build_name_lookup(name_map: &NameMap) -> DesignNameLookup<'_> {
    let mut by_module = HashMap::new();
    for module in &name_map.modules {
        let mut by_sv_name = HashMap::new();
        let mut is_hls = false;
        let mut has_start = false;
        let mut has_done = false;
        let mut has_busy = false;
        let mut has_in_valid = false;
        let mut has_out_valid = false;
        for signal in &module.signals {
            if signal.kind == "Var" || signal.sv_name.starts_with("_c_") {
                is_hls = true;
            }
            match signal.lucid_name.as_str() {
                "start" => has_start = true,
                "done" => has_done = true,
                "busy" => has_busy = true,
                "in_valid" => has_in_valid = true,
                "out_valid" => has_out_valid = true,
                _ => {}
            }
            by_sv_name.insert(signal.sv_name.as_str(), signal);
        }
        if (has_start && has_done && has_busy) || (has_in_valid && has_out_valid) {
            is_hls = true;
        }
        let lookup = ModuleNameLookup {
            lucid_module: module.lucid_module.as_str(),
            sv_module: module.sv_module.as_str(),
            is_hls,
            by_sv_name,
        };
        by_module.insert(module.sv_module.as_str(), lookup);
    }
    DesignNameLookup { by_module }
}

impl<'a> DesignNameLookup<'a> {
    fn for_scope(&self, hierarchy: &Hierarchy, scope: &Scope) -> Option<&ModuleNameLookup<'a>> {
        if let Some(component) = scope.component(hierarchy)
            && let Some(found) = self.by_module.get(component)
        {
            return Some(found);
        }
        let name = scope.name(hierarchy);
        if let Some(found) = self.by_module.get(name) {
            return Some(found);
        }
        // VCD files omit module type names (`scope.component()` is None) and only
        // record instance names (e.g. `u_gcd` for `gcd__WIDTH_16`). Match such
        // scopes by verifying that every mapped SV signal of a known module is
        // present in this scope (or in its synthetic `u_core` child for pipelines).
        if scope.component(hierarchy).is_none() {
            let scope_vars: HashSet<&str> = scope
                .vars(hierarchy)
                .map(|v| hierarchy[v].name(hierarchy))
                .collect();
            if scope_vars.is_empty() {
                return None;
            }
            let core_vars: HashSet<&str> = scope
                .scopes(hierarchy)
                .filter(|&child_ref| hierarchy[child_ref].name(hierarchy) == "u_core")
                .flat_map(|child_ref| hierarchy[child_ref].vars(hierarchy))
                .map(|v| hierarchy[v].name(hierarchy))
                .collect();
            let mut best: Option<(usize, &ModuleNameLookup<'a>)> = None;
            for lookup in self.by_module.values() {
                if lookup.by_sv_name.is_empty() {
                    continue;
                }
                let all_present = lookup.by_sv_name.values().all(|sig| {
                    scope_vars.contains(sig.sv_name.as_str())
                        || (sig.kind == "Var" && core_vars.contains(sig.sv_name.as_str()))
                });
                if !all_present {
                    continue;
                }
                // Require at least one distinctive non-generic signal (or >= 3 matched signals)
                // so tiny primitive cells like `std_reg` never false-match a user module.
                let score = lookup.by_sv_name.len();
                let distinctive = lookup.by_sv_name.values().any(|sig| {
                    sig.kind == "Var"
                        || sig.sv_name.starts_with("_c_")
                        || sig.sv_name.starts_with("D_")
                        || !matches!(sig.lucid_name.as_str(), "clk" | "rst" | "in" | "out")
                });
                if distinctive && best.is_none_or(|(best_score, _)| score > best_score) {
                    best = Some((score, lookup));
                }
            }
            return best.map(|(_, lookup)| lookup);
        }
        None
    }

    fn display_scope_name<'b>(
        &self,
        raw_name: &'b str,
        module_lookup: Option<&ModuleNameLookup<'a>>,
    ) -> &'b str
    where
        'a: 'b,
    {
        if let Some(lookup) = module_lookup
            && raw_name == lookup.sv_module
        {
            return lookup.lucid_module;
        }
        if let Some(lookup) = self.by_module.get(raw_name) {
            return lookup.lucid_module;
        }
        raw_name
    }
}

fn build_root_groups(
    wave: &wellen::simple::Waveform,
    root_scope_ref: ScopeRef,
    time_table_ps: &[u64],
    options: &WaveformLoadOptions<'_>,
    name_lookup: Option<&DesignNameLookup<'_>>,
) -> Vec<WaveGroup> {
    let hierarchy = wave.hierarchy();
    let root_scope = &hierarchy[root_scope_ref];
    let raw_root_name = root_scope.name(hierarchy);
    let module_lookup = name_lookup.and_then(|lookup| {
        options
            .target_module
            .and_then(|m| lookup.by_module.get(m))
            .or_else(|| lookup.for_scope(hierarchy, root_scope))
    });
    let root_name = name_lookup
        .map(|lookup| lookup.display_scope_name(raw_root_name, module_lookup))
        .unwrap_or(raw_root_name)
        .to_owned();

    // Map var names in the root scope for fast lookup.
    let mut root_vars: Vec<VarRef> = Vec::new();
    let mut var_by_name: HashMap<String, VarRef> = HashMap::new();
    let mut seen_var_names: HashSet<String> = HashSet::new();
    for var_ref in root_scope.vars(hierarchy) {
        let name = hierarchy[var_ref].name(hierarchy);
        if is_internal_simulator_var(name) {
            continue;
        }
        if seen_var_names.insert(name.to_owned()) {
            var_by_name.insert(name.to_owned(), var_ref);
            root_vars.push(var_ref);
        }
    }

    let mut groups = Vec::new();
    let mut consumed_vars: HashSet<VarRef> = HashSet::new();

    if options.style == ScopeStyle::Dut && !options.ports.is_empty() {
        let mut port_signals = Vec::new();
        for port in options.ports {
            let var_ref = var_by_name
                .get(&port.sv_name)
                .or_else(|| var_by_name.get(&port.lucid_name))
                .copied();
            let Some(var_ref) = var_ref else {
                continue;
            };
            consumed_vars.insert(var_ref);
            let var = &hierarchy[var_ref];
            let transitions = decode_signal(wave, var.signal_ref(), port.bits, time_table_ps);
            let mut role = match port.direction.as_str() {
                "input" => SignalRole::Input,
                "output" => SignalRole::Output,
                "inout" => SignalRole::InOut,
                _ => SignalRole::Internal,
            };
            let is_clock = port.bits == 1 && is_clock_signal(&port.lucid_name, &transitions);
            if is_clock {
                role = SignalRole::Clock;
            }
            let is_static = transitions.len() <= 1;
            let default_radix = default_radix_for(port.bits, port.signed);
            let id = format!("ports/{}", port.lucid_name);
            let full_path = format!("{root_name}.{}", port.lucid_name);
            let children = expand_layout_children(
                &id,
                &full_path,
                &port.lucid_name,
                &port.layout,
                0,
                port.bits,
                port.signed,
                role,
                &transitions,
            );
            port_signals.push(WaveSignal {
                id,
                name: port.lucid_name.clone(),
                full_path,
                bits: port.bits,
                signed: port.signed,
                role,
                is_clock,
                is_static,
                default_radix,
                transitions,
                children,
            });
        }

        groups.push(WaveGroup {
            id: "ports".to_owned(),
            label: "Ports".to_owned(),
            default_expanded: true,
            signals: port_signals,
            subgroups: Vec::new(),
        });

        let mut internal_signals = build_scope_signals(
            wave,
            &root_vars,
            &consumed_vars,
            &root_name,
            "internal",
            time_table_ps,
            module_lookup,
            true,
        );
        if module_lookup.is_some_and(|l| l.is_hls) {
            append_hls_core_vars(
                wave,
                root_scope,
                &root_name,
                "internal",
                time_table_ps,
                module_lookup,
                &mut internal_signals,
            );
        }
        if !internal_signals.is_empty() {
            groups.push(WaveGroup {
                id: "internal".to_owned(),
                label: "Internal (DFF / Sig)".to_owned(),
                default_expanded: false,
                signals: internal_signals,
                subgroups: Vec::new(),
            });
        }
    } else {
        // SystemVerilog testbench (or Python without PortShapes): show top-level signals expanded.
        let mut top_signals = build_scope_signals(
            wave,
            &root_vars,
            &consumed_vars,
            &root_name,
            "top",
            time_table_ps,
            module_lookup,
            false,
        );
        if module_lookup.is_some_and(|l| l.is_hls) {
            append_hls_core_vars(
                wave,
                root_scope,
                &root_name,
                "top",
                time_table_ps,
                module_lookup,
                &mut top_signals,
            );
        }
        let top_label = if options.style == ScopeStyle::Testbench {
            format!("Testbench ({root_name})")
        } else {
            format!("Signals ({root_name})")
        };
        groups.push(WaveGroup {
            id: "top".to_owned(),
            label: top_label,
            default_expanded: true,
            signals: top_signals,
            subgroups: Vec::new(),
        });
    }

    // Submodules under root scope.
    let parent_is_hls = module_lookup.is_some_and(|l| l.is_hls);
    let mut submodules = Vec::new();
    for child_scope_ref in root_scope.scopes(hierarchy) {
        if should_skip_hls_child_scope(hierarchy, child_scope_ref, parent_is_hls, name_lookup) {
            continue;
        }
        let child_group = build_submodule_group(
            wave,
            child_scope_ref,
            &root_name,
            "sub",
            time_table_ps,
            name_lookup,
        );
        if !group_is_empty(&child_group) {
            submodules.push(child_group);
        }
    }
    if !submodules.is_empty() {
        // For SV testbenches that have a single DUT child and few top signals, show the DUT group
        // right at top level (collapsed unless top has no signals) for super clean navigation.
        if options.style == ScopeStyle::Testbench {
            let expand_first = groups.first().is_none_or(|g| g.signals.is_empty());
            for (idx, mut sub) in submodules.into_iter().enumerate() {
                if idx == 0 && expand_first {
                    sub.default_expanded = true;
                }
                groups.push(sub);
            }
        } else {
            groups.push(WaveGroup {
                id: "submodules".to_owned(),
                label: "Submodules".to_owned(),
                default_expanded: false,
                signals: Vec::new(),
                subgroups: submodules,
            });
        }
    }

    groups
}

fn should_skip_hls_child_scope(
    hierarchy: &Hierarchy,
    child_scope_ref: ScopeRef,
    parent_is_hls: bool,
    name_lookup: Option<&DesignNameLookup<'_>>,
) -> bool {
    let child = &hierarchy[child_scope_ref];
    let child_name = child.name(hierarchy);
    if let Some(component) = child.component(hierarchy)
        && is_internal_calyx_primitive_component(component)
    {
        return true;
    }
    if !parent_is_hls {
        return false;
    }
    // Synthetic Calyx pipeline core wrapper (`u_core`) is flattened into its parent scope.
    if child_name == "u_core"
        || child
            .component(hierarchy)
            .is_some_and(|c| c.ends_with("__core"))
    {
        return true;
    }
    // Inside an HLS module, only expose child scopes that correspond to real
    // user-declared sub-HLS modules present in `NameMap` (hiding internal
    // `std_reg`, `std_add`, `fsm`, `V_*` primitive cells).
    name_lookup.is_some_and(|lookup| lookup.for_scope(hierarchy, child).is_none())
}

/// Promotes mapped user `var` signals from a Calyx-backed `hls pipeline`'s
/// synthetic `u_core` child scope directly into the parent pipeline's signal
/// list so users see their `var`s cleanly without an extra `u_core` wrapper level.
fn append_hls_core_vars(
    wave: &wellen::simple::Waveform,
    parent_scope: &Scope,
    scope_path: &str,
    id_prefix: &str,
    time_table_ps: &[u64],
    module_lookup: Option<&ModuleNameLookup<'_>>,
    out: &mut Vec<WaveSignal>,
) {
    let Some(lookup) = module_lookup else {
        return;
    };
    let hierarchy = wave.hierarchy();
    let existing_names: HashSet<String> = out.iter().map(|s| s.name.clone()).collect();
    for child_ref in parent_scope.scopes(hierarchy) {
        let child = &hierarchy[child_ref];
        let is_core = child.name(hierarchy) == "u_core"
            || child
                .component(hierarchy)
                .is_some_and(|c| c.ends_with("__core"));
        if !is_core {
            continue;
        }
        let mut core_vars = Vec::new();
        for var_ref in child.vars(hierarchy) {
            let sv_name = hierarchy[var_ref].name(hierarchy);
            if let Some(mapped) = lookup.by_sv_name.get(sv_name).copied()
                && mapped.kind == "Var"
                && !existing_names.contains(&mapped.lucid_name)
            {
                core_vars.push(var_ref);
            }
        }
        if !core_vars.is_empty() {
            let empty = HashSet::new();
            out.extend(build_scope_signals(
                wave,
                &core_vars,
                &empty,
                scope_path,
                id_prefix,
                time_table_ps,
                Some(lookup),
                false,
            ));
        }
    }
}

fn build_submodule_group(
    wave: &wellen::simple::Waveform,
    scope_ref: ScopeRef,
    parent_path: &str,
    id_prefix: &str,
    time_table_ps: &[u64],
    name_lookup: Option<&DesignNameLookup<'_>>,
) -> WaveGroup {
    let hierarchy = wave.hierarchy();
    let scope = &hierarchy[scope_ref];
    let raw_scope_name = scope.name(hierarchy);
    let module_lookup = name_lookup.and_then(|lookup| lookup.for_scope(hierarchy, scope));
    let scope_name = name_lookup
        .map(|lookup| lookup.display_scope_name(raw_scope_name, module_lookup))
        .unwrap_or(raw_scope_name);
    let full_scope_path = format!("{parent_path}.{scope_name}");
    let group_id = format!("{id_prefix}/{scope_name}");

    let mut vars = Vec::new();
    let mut seen_names = HashSet::new();
    for var_ref in scope.vars(hierarchy) {
        let name = hierarchy[var_ref].name(hierarchy);
        if is_internal_simulator_var(name) {
            continue;
        }
        if seen_names.insert(name.to_owned()) {
            vars.push(var_ref);
        }
    }

    let empty = HashSet::new();
    let mut signals = build_scope_signals(
        wave,
        &vars,
        &empty,
        &full_scope_path,
        &group_id,
        time_table_ps,
        module_lookup,
        true,
    );
    let is_hls = module_lookup.is_some_and(|l| l.is_hls);
    if is_hls {
        append_hls_core_vars(
            wave,
            scope,
            &full_scope_path,
            &group_id,
            time_table_ps,
            module_lookup,
            &mut signals,
        );
    }

    let mut subgroups = Vec::new();
    for child in scope.scopes(hierarchy) {
        if should_skip_hls_child_scope(hierarchy, child, is_hls, name_lookup) {
            continue;
        }
        let sub = build_submodule_group(
            wave,
            child,
            &full_scope_path,
            &group_id,
            time_table_ps,
            name_lookup,
        );
        if !group_is_empty(&sub) {
            subgroups.push(sub);
        }
    }

    WaveGroup {
        id: group_id,
        label: scope_name.to_owned(),
        default_expanded: false,
        signals,
        subgroups,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_scope_signals(
    wave: &wellen::simple::Waveform,
    vars: &[VarRef],
    consumed: &HashSet<VarRef>,
    scope_path: &str,
    id_prefix: &str,
    time_table_ps: &[u64],
    module_lookup: Option<&ModuleNameLookup<'_>>,
    pair_dffs: bool,
) -> Vec<WaveSignal> {
    let hierarchy = wave.hierarchy();
    let mut raw_signals = Vec::new();
    let is_hls_scope = module_lookup.is_some_and(|l| l.is_hls);

    for &var_ref in vars {
        if consumed.contains(&var_ref) {
            continue;
        }
        let var = &hierarchy[var_ref];
        let sv_name = var.name(hierarchy);
        let mapped = module_lookup.and_then(|lookup| lookup.by_sv_name.get(sv_name).copied());
        // Hide compiler-synthesized HLS / Calyx internal nets unless mapped in NameMap.
        if mapped.is_none() && (is_internal_hls_var(sv_name) || is_hls_scope) {
            continue;
        }
        let display_name = mapped
            .map(|sig| sig.lucid_name.clone())
            .unwrap_or_else(|| sv_name.to_owned());
        let bits = var.length(hierarchy).unwrap_or(1);
        let transitions = decode_signal(wave, var.signal_ref(), bits, time_table_ps);
        let is_clock = bits == 1 && is_clock_signal(&display_name, &transitions);
        let role = if is_clock {
            SignalRole::Clock
        } else {
            role_from_var_and_map(var.direction(), mapped)
        };
        let is_static = transitions.len() <= 1;
        let signed = false;
        let default_radix = default_radix_for(bits, signed);

        raw_signals.push(WaveSignal {
            id: format!("{id_prefix}/{display_name}"),
            full_path: format!("{scope_path}.{display_name}"),
            name: display_name,
            bits,
            signed,
            role,
            is_clock,
            is_static,
            default_radix,
            transitions,
            children: Vec::new(),
        });
    }

    if !pair_dffs {
        return raw_signals;
    }

    // Tuck `<dff>.d` cleanly under `<dff>.q` so internal DFF lists stay half as noisy.
    let mut dff_d_by_base: HashMap<String, WaveSignal> = HashMap::new();
    let mut q_bases: HashSet<String> = HashSet::new();
    for sig in &raw_signals {
        if let Some(base) = sig.name.strip_suffix(".q") {
            q_bases.insert(base.to_owned());
        }
    }
    let mut kept = Vec::with_capacity(raw_signals.len());
    for sig in raw_signals {
        if let Some(base) = sig.name.strip_suffix(".d")
            && q_bases.contains(base)
        {
            dff_d_by_base.insert(base.to_owned(), sig);
            continue;
        }
        kept.push(sig);
    }
    for sig in &mut kept {
        if let Some(base) = sig.name.strip_suffix(".q")
            && let Some(d_sig) = dff_d_by_base.remove(base)
        {
            sig.children.push(d_sig);
        }
    }
    // Re-append any unpaired `.d` signals just in case.
    kept.extend(dff_d_by_base.into_values());
    kept
}

fn role_from_var_and_map(direction: VarDirection, mapped: Option<&SignalName>) -> SignalRole {
    if let Some(sig) = mapped {
        match sig.kind.as_str() {
            "Input" => return SignalRole::Input,
            "Output" => return SignalRole::Output,
            "InOut" => return SignalRole::InOut,
            _ => {}
        }
    }
    match direction {
        VarDirection::Input => SignalRole::Input,
        VarDirection::Output => SignalRole::Output,
        VarDirection::InOut => SignalRole::InOut,
        _ => SignalRole::Internal,
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_layout_children(
    parent_id: &str,
    parent_path: &str,
    parent_name: &str,
    layout: &Layout,
    base_lsb: u32,
    total_bits: u32,
    signed: bool,
    role: SignalRole,
    parent_transitions: &[Transition],
) -> Vec<WaveSignal> {
    match layout {
        Layout::Bits => Vec::new(),
        Layout::Array { len, stride, elem } => {
            if *len == 0 || *len > MAX_EXPANDED_ARRAY_ELEMS || *stride == 0 {
                return Vec::new();
            }
            let mut children = Vec::with_capacity(*len as usize);
            for index in 0..*len {
                let Some(offset) = index.checked_mul(*stride) else {
                    break;
                };
                let Some(elem_lsb) = base_lsb.checked_add(offset) else {
                    break;
                };
                let elem_transitions =
                    slice_transitions(parent_transitions, total_bits, elem_lsb, *stride);
                let name = format!("{parent_name}[{index}]");
                let id = format!("{parent_id}/[{index}]");
                let full_path = format!("{parent_path}[{index}]");
                let is_static = elem_transitions.len() <= 1;
                let elem_signed = signed && matches!(elem.as_ref(), Layout::Bits);
                let nested = expand_layout_children(
                    &id,
                    &full_path,
                    &name,
                    elem,
                    0,
                    *stride,
                    signed,
                    role,
                    &elem_transitions,
                );
                children.push(WaveSignal {
                    id,
                    name,
                    full_path,
                    bits: *stride,
                    signed: elem_signed,
                    role,
                    is_clock: false,
                    is_static,
                    default_radix: default_radix_for(*stride, elem_signed),
                    transitions: elem_transitions,
                    children: nested,
                });
            }
            children
        }
        Layout::Struct { members } => {
            let mut children = Vec::with_capacity(members.len());
            for (member_name, m_lsb, m_bits, m_signed, m_layout) in members {
                if *m_bits == 0 {
                    continue;
                }
                let Some(abs_lsb) = base_lsb.checked_add(*m_lsb) else {
                    continue;
                };
                let member_transitions =
                    slice_transitions(parent_transitions, total_bits, abs_lsb, *m_bits);
                let id = format!("{parent_id}.{member_name}");
                let full_path = format!("{parent_path}.{member_name}");
                let is_static = member_transitions.len() <= 1;
                let nested = expand_layout_children(
                    &id,
                    &full_path,
                    member_name,
                    m_layout,
                    0,
                    *m_bits,
                    *m_signed,
                    role,
                    &member_transitions,
                );
                children.push(WaveSignal {
                    id,
                    name: member_name.clone(),
                    full_path,
                    bits: *m_bits,
                    signed: *m_signed,
                    role,
                    is_clock: false,
                    is_static,
                    default_radix: default_radix_for(*m_bits, *m_signed),
                    transitions: member_transitions,
                    children: nested,
                });
            }
            children
        }
    }
}

fn slice_transitions(
    parent: &[Transition],
    total_bits: u32,
    lsb: u32,
    width: u32,
) -> Vec<Transition> {
    let mut out: Vec<Transition> = Vec::new();
    let total = total_bits as usize;
    let width_usize = width as usize;
    let lsb_usize = lsb as usize;
    if width_usize == 0
        || lsb_usize
            .checked_add(width_usize)
            .is_none_or(|end| end > total)
    {
        return out;
    }
    let start = total - lsb_usize - width_usize;
    let end = total - lsb_usize;

    for transition in parent {
        let sliced = match &transition.value {
            SignalValueKind::Bits(bits) => {
                let padded = normalize_bit_width(bits, total);
                let slice = &padded[start..end];
                if width == 1 {
                    SignalValueKind::Bit(BitState::from_char(slice.chars().next().unwrap_or('x')))
                } else {
                    SignalValueKind::Bits(slice.to_owned())
                }
            }
            SignalValueKind::Bit(bit) if width == 1 => SignalValueKind::Bit(*bit),
            _ => continue,
        };
        if out.last().is_some_and(|prev| prev.value == sliced) {
            continue;
        }
        out.push(Transition {
            time_ps: transition.time_ps,
            value: sliced,
        });
    }
    out
}

fn normalize_bit_width(bits: &str, width: usize) -> String {
    if bits.len() == width {
        bits.to_owned()
    } else if bits.len() < width {
        let pad = width - bits.len();
        let mut s = String::with_capacity(width);
        for _ in 0..pad {
            s.push('0');
        }
        s.push_str(bits);
        s
    } else {
        bits[bits.len() - width..].to_owned()
    }
}

fn decode_signal(
    wave: &wellen::simple::Waveform,
    signal_ref: SignalRef,
    bits: u32,
    time_table_ps: &[u64],
) -> Vec<Transition> {
    let Some(signal) = wave.get_signal(signal_ref) else {
        return Vec::new();
    };
    decode_wellen_signal(signal, bits, time_table_ps)
}

fn decode_wellen_signal(signal: &Signal, bits: u32, time_table_ps: &[u64]) -> Vec<Transition> {
    let mut transitions: Vec<Transition> = Vec::new();
    for (time_idx, value_ref) in signal.iter_changes() {
        let Some(&time_ps) = time_table_ps.get(time_idx as usize) else {
            continue;
        };
        let value = match value_ref {
            SignalValueRef::BitVec(bv) => {
                let raw = bv.bit_string().to_ascii_lowercase();
                if bits <= 1 && raw.len() == 1 {
                    SignalValueKind::Bit(BitState::from_char(raw.chars().next().unwrap_or('x')))
                } else {
                    SignalValueKind::Bits(normalize_bit_width(&raw, bits.max(1) as usize))
                }
            }
            SignalValueRef::Real(r) => SignalValueKind::Real(r),
            SignalValueRef::String(s) => SignalValueKind::Text(s.to_owned()),
            SignalValueRef::Event => SignalValueKind::Bit(BitState::One),
        };
        if let Some(last) = transitions.last_mut() {
            if last.time_ps == time_ps {
                // Keep final settled delta value at the same timestamp; drop if it settled back
                // to the previous transition's value.
                last.value = value;
                if transitions.len() >= 2
                    && transitions[transitions.len() - 2].value
                        == transitions[transitions.len() - 1].value
                {
                    transitions.pop();
                }
                continue;
            }
            if last.value == value {
                continue;
            }
        }
        transitions.push(Transition { time_ps, value });
    }
    transitions
}

fn default_radix_for(bits: u32, signed: bool) -> ValueRadix {
    if signed {
        ValueRadix::SignedDec
    } else if bits <= 4 {
        ValueRadix::UnsignedDec
    } else {
        ValueRadix::Hex
    }
}

fn is_clock_signal(name: &str, transitions: &[Transition]) -> bool {
    if transitions.len() < 4 {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    let looks_like_clk_name =
        lower == "clk" || lower == "clock" || lower.ends_with("_clk") || lower.starts_with("clk_");

    let mut alternating_count = 0usize;
    let mut half_periods = Vec::new();
    let mut prev: Option<(u64, BitState)> = None;
    for t in transitions {
        let SignalValueKind::Bit(state) = t.value else {
            return false;
        };
        if !matches!(state, BitState::Zero | BitState::One) {
            continue;
        }
        if let Some((prev_t, prev_state)) = prev
            && prev_state != state
            && t.time_ps > prev_t
        {
            alternating_count += 1;
            half_periods.push(t.time_ps - prev_t);
        }
        prev = Some((t.time_ps, state));
    }

    if alternating_count < 3 {
        return false;
    }
    if looks_like_clk_name {
        return true;
    }
    // Require strong periodicity (at least 6 toggles and >=85% identical half-periods) for non-clk names.
    if half_periods.len() < 6 {
        return false;
    }
    let mut sorted = half_periods.clone();
    sorted.sort_unstable();
    let median = sorted[sorted.len() / 2];
    if median == 0 {
        return false;
    }
    let matching = half_periods.iter().filter(|&&dt| dt == median).count();
    matching * 100 >= half_periods.len() * 85
}

fn detect_clock_period_ps(transitions: &[Transition]) -> Option<u64> {
    let edges = extract_rising_edges(transitions);
    if edges.len() < 2 {
        return None;
    }
    let mut periods: Vec<u64> = edges
        .windows(2)
        .filter_map(|w| w[1].checked_sub(w[0]).filter(|&dt| dt > 0))
        .collect();
    if periods.is_empty() {
        return None;
    }
    periods.sort_unstable();
    Some(periods[periods.len() / 2])
}

fn extract_rising_edges(transitions: &[Transition]) -> Vec<u64> {
    let mut edges = Vec::new();
    let mut prev_state: Option<BitState> = None;
    for t in transitions {
        if let SignalValueKind::Bit(state) = t.value {
            if state == BitState::One && prev_state == Some(BitState::Zero) {
                edges.push(t.time_ps);
            }
            prev_state = Some(state);
        }
    }
    edges
}

fn find_primary_clock(groups: &[WaveGroup]) -> Option<&WaveSignal> {
    for group in groups {
        if let Some(sig) = group.signals.iter().find(|s| s.is_clock) {
            return Some(sig);
        }
    }
    for group in groups {
        if let Some(sig) = find_primary_clock(&group.subgroups) {
            return Some(sig);
        }
    }
    None
}

fn group_is_empty(group: &WaveGroup) -> bool {
    group.signals.is_empty() && group.subgroups.iter().all(group_is_empty)
}

fn parse_signed_bigint(bits: &str) -> Option<BigInt> {
    if bits.is_empty() || !bits.bytes().all(|b| matches!(b, b'0' | b'1')) {
        return None;
    }
    let unsigned = BigUint::parse_bytes(bits.as_bytes(), 2)?;
    if bits.starts_with('1') {
        let modulus = BigInt::from(1u8) << bits.len();
        Some(BigInt::from_biguint(Sign::Plus, unsigned) - modulus)
    } else {
        Some(BigInt::from_biguint(Sign::Plus, unsigned))
    }
}

fn format_bits(bits: &str, radix: ValueRadix, default_signed: bool) -> String {
    if bits.is_empty() {
        return String::new();
    }
    let all_zero_one = bits.bytes().all(|b| matches!(b, b'0' | b'1'));
    match radix {
        ValueRadix::Binary => format!("0b{bits}"),
        ValueRadix::Hex => format_hex(bits),
        ValueRadix::UnsignedDec => {
            if all_zero_one {
                BigUint::parse_bytes(bits.as_bytes(), 2)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| format_hex(bits))
            } else {
                format_hex(bits)
            }
        }
        ValueRadix::SignedDec => {
            if all_zero_one {
                parse_signed_bigint(bits)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| format_hex(bits))
            } else {
                format_hex(bits)
            }
        }
        ValueRadix::Analog => {
            if all_zero_one {
                if default_signed {
                    parse_signed_bigint(bits)
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| format_hex(bits))
                } else {
                    BigUint::parse_bytes(bits.as_bytes(), 2)
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| format_hex(bits))
                }
            } else {
                format_hex(bits)
            }
        }
        ValueRadix::Ascii => {
            if !all_zero_one || bits.len() < 8 {
                return format_hex(bits);
            }
            let padded_len = bits.len().div_ceil(8) * 8;
            let padded = normalize_bit_width(bits, padded_len);
            let mut text = String::new();
            for chunk in padded.as_bytes().chunks(8) {
                let s = std::str::from_utf8(chunk).unwrap_or("00000000");
                let byte = u8::from_str_radix(s, 2).unwrap_or(0);
                if byte.is_ascii_graphic() || byte == b' ' {
                    text.push(byte as char);
                } else {
                    text.push('.');
                }
            }
            format!("\"{text}\"")
        }
        ValueRadix::Enum => {
            if all_zero_one && bits.len() <= 4 {
                BigUint::parse_bytes(bits.as_bytes(), 2)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| format_hex(bits))
            } else {
                format_hex(bits)
            }
        }
    }
}

fn format_hex(bits: &str) -> String {
    let nibble_count = bits.len().div_ceil(4);
    let pad = nibble_count * 4 - bits.len();
    let pad_char = if pad > 0 && bits[..bits.len().min(4 - pad)].bytes().all(|b| b == b'z') {
        'z'
    } else {
        '0'
    };
    let mut padded = String::with_capacity(nibble_count * 4);
    for _ in 0..pad {
        padded.push(pad_char);
    }
    padded.push_str(bits);

    let mut out = String::with_capacity(nibble_count + 2);
    out.push_str("0x");
    for chunk in padded.as_bytes().chunks(4) {
        if chunk.iter().any(|&b| !matches!(b, b'0' | b'1' | b'z')) {
            out.push('X');
        } else if chunk.iter().all(|&b| b == b'z') {
            out.push('Z');
        } else if chunk.contains(&b'z') {
            out.push('z');
        } else {
            let mut val = 0u8;
            for &b in chunk {
                val = (val << 1) | u8::from(b == b'1');
            }
            let ch = match val {
                0..=9 => (b'0' + val) as char,
                _ => (b'A' + (val - 10)) as char,
            };
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::*;

    struct TempVcd {
        dir: PathBuf,
        path: PathBuf,
    }

    impl TempVcd {
        fn write(file_name: &str, contents: impl AsRef<[u8]>) -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("alchitry-wave-test-{}-{id}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join(file_name);
            fs::write(&path, contents).unwrap();
            Self { dir, path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempVcd {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    const COUNTER_VCD: &str = r#"$timescale 1ns $end
$scope module TOP $end
$scope module counter $end
$var wire 1 ! clk $end
$var wire 1 " rst $end
$var wire 16 # grid $end
$var wire 4 $ D_ctr_q $end
$var wire 4 % D_ctr_d $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
0!
1"
b0000000000000000 #
b0000 $
b0001 %
#5
1!
#10
0!
0"
b0000000100000010 #
b0001 $
b0010 %
#15
1!
#20
0!
b0000001100000100 #
b0010 $
b0011 %
#25
1!
#30
0!
"#;

    fn counter_ports() -> Vec<PortShape> {
        vec![
            PortShape {
                lucid_name: "clk".to_owned(),
                sv_name: "clk".to_owned(),
                direction: "input".to_owned(),
                signed: false,
                bits: 1,
                layout: Layout::Bits,
            },
            PortShape {
                lucid_name: "rst".to_owned(),
                sv_name: "rst".to_owned(),
                direction: "input".to_owned(),
                signed: false,
                bits: 1,
                layout: Layout::Bits,
            },
            PortShape {
                lucid_name: "grid".to_owned(),
                sv_name: "grid".to_owned(),
                direction: "output".to_owned(),
                signed: false,
                bits: 16,
                layout: Layout::Array {
                    len: 2,
                    stride: 8,
                    elem: Box::new(Layout::Bits),
                },
            },
        ]
    }

    fn counter_name_map() -> NameMap {
        NameMap {
            modules: vec![lucid_sv::ModuleName {
                lucid_module: "counter".to_owned(),
                lucid_file: "counter.luc".to_owned(),
                sv_module: "counter".to_owned(),
                sv_file: "counter.sv".to_owned(),
                signals: vec![
                    SignalName {
                        lucid_name: "ctr.q".to_owned(),
                        sv_name: "D_ctr_q".to_owned(),
                        kind: "DffQ".to_owned(),
                        start: 0,
                        end: 5,
                        shape: None,
                        dims: Vec::new(),
                    },
                    SignalName {
                        lucid_name: "ctr.d".to_owned(),
                        sv_name: "D_ctr_d".to_owned(),
                        kind: "DffD".to_owned(),
                        start: 6,
                        end: 11,
                        shape: None,
                        dims: Vec::new(),
                    },
                ],
                instances: Vec::new(),
                timing_constraints: Vec::new(),
            }],
        }
    }

    fn make_signal(
        name: &str,
        bits: u32,
        signed: bool,
        is_clock: bool,
        transitions: Vec<Transition>,
    ) -> WaveSignal {
        WaveSignal {
            id: format!("sig/{name}"),
            name: name.to_owned(),
            full_path: format!("top.{name}"),
            bits,
            signed,
            role: if is_clock {
                SignalRole::Clock
            } else {
                SignalRole::Internal
            },
            is_clock,
            is_static: transitions.len() <= 1,
            default_radix: default_radix_for(bits, signed),
            transitions,
            children: Vec::new(),
        }
    }

    #[test]
    fn formats_time_units_cleanly() {
        assert_eq!(format_time_ps(0), "0 ns");
        assert_eq!(format_time_ps(500), "500 ps");
        assert_eq!(format_time_ps(999), "999 ps");
        assert_eq!(format_time_ps(1_000), "1 ns");
        assert_eq!(format_time_ps(10_000), "10 ns");
        assert_eq!(format_time_ps(12_500), "12.5 ns");
        assert_eq!(format_time_ps(999_999), "999.999 ns");
        assert_eq!(format_time_ps(1_000_000), "1 µs");
        assert_eq!(format_time_ps(1_250_000), "1.25 µs");
        assert_eq!(format_time_ps(1_000_000_000), "1 ms");
        assert_eq!(format_time_ps(1_500_000_000), "1.5 ms");
        assert_eq!(format_time_ps(2_000_000_000), "2 ms");
        assert_eq!(format_time_ps(1_000_000_000_000), "1 s");
        assert_eq!(format_time_ps(2_500_000_000_000), "2.5 s");
    }

    #[test]
    fn convert_to_ps_handles_all_timescale_units_factors_none_and_saturation() {
        assert_eq!(convert_to_ps(42, None), 42);
        let ts = |factor, unit| Some(wellen::Timescale { factor, unit });
        assert_eq!(convert_to_ps(5, ts(1, TimescaleUnit::PicoSeconds)), 5);
        assert_eq!(convert_to_ps(5, ts(10, TimescaleUnit::PicoSeconds)), 50);
        assert_eq!(convert_to_ps(3, ts(1, TimescaleUnit::NanoSeconds)), 3_000);
        assert_eq!(convert_to_ps(3, ts(10, TimescaleUnit::NanoSeconds)), 30_000);
        assert_eq!(
            convert_to_ps(2, ts(1, TimescaleUnit::MicroSeconds)),
            2_000_000
        );
        assert_eq!(
            convert_to_ps(2, ts(1, TimescaleUnit::MilliSeconds)),
            2_000_000_000
        );
        assert_eq!(
            convert_to_ps(2, ts(1, TimescaleUnit::Seconds)),
            2_000_000_000_000
        );
        assert_eq!(convert_to_ps(2_500, ts(1, TimescaleUnit::FemtoSeconds)), 2);
        assert_eq!(
            convert_to_ps(3_000_000, ts(1, TimescaleUnit::AttoSeconds)),
            3
        );
        assert_eq!(
            convert_to_ps(4_000_000_000, ts(1, TimescaleUnit::ZeptoSeconds)),
            4
        );
        assert_eq!(convert_to_ps(77, ts(10, TimescaleUnit::Unknown)), 77);
        // Zero factor clamps to 1; huge values saturate instead of overflowing.
        assert_eq!(convert_to_ps(5, ts(0, TimescaleUnit::NanoSeconds)), 5_000);
        assert_eq!(
            convert_to_ps(u64::MAX, ts(10, TimescaleUnit::Seconds)),
            u64::MAX
        );
    }

    #[test]
    fn formats_two_state_bits_across_hex_dec_signed_and_binary() {
        let val = SignalValueKind::Bits("11111011".to_owned());
        assert_eq!(val.format(ValueRadix::Hex, false), "0xFB");
        assert_eq!(val.format(ValueRadix::UnsignedDec, false), "251");
        assert_eq!(val.format(ValueRadix::SignedDec, true), "-5");
        assert_eq!(val.format(ValueRadix::Binary, false), "0b11111011");
        assert_eq!(val.format(ValueRadix::Analog, false), "251");
        assert_eq!(val.format(ValueRadix::Analog, true), "-5");

        // >64-bit hex value (72 bits = 18 nibbles).
        let wide = SignalValueKind::Bits(format!("1010{}", "0".repeat(64) + "1101"));
        assert_eq!(wide.format(ValueRadix::Hex, false), "0xA0000000000000000D");
    }

    #[test]
    fn formats_ascii_bit_strings() {
        let ascii = SignalValueKind::Bits("0100100001101001".to_owned());
        assert_eq!(ascii.format(ValueRadix::Ascii, false), "\"Hi\"");

        // Non-printable bytes become `.`, and spaces stay visible.
        let non_printable = SignalValueKind::Bits("000000000010000001111111".to_owned());
        assert_eq!(non_printable.format(ValueRadix::Ascii, false), "\". .\"");

        // <8-bit values or four-state values fall back to hex.
        let narrow = SignalValueKind::Bits("0101".to_owned());
        assert_eq!(narrow.format(ValueRadix::Ascii, false), "0x5");
        let unknown = SignalValueKind::Bits("01001000xxxxxxxx".to_owned());
        assert_eq!(unknown.format(ValueRadix::Ascii, false), "0x48XX");
    }

    #[test]
    fn detects_and_formats_four_state_x_and_z_values() {
        let unknown = SignalValueKind::Bits("0101xxxx".to_owned());
        assert!(unknown.has_x());
        assert!(!unknown.has_z());
        assert!(!unknown.is_all_z());
        assert!(!unknown.is_two_state());
        assert_eq!(unknown.format(ValueRadix::Hex, false), "0x5X");
        assert_eq!(unknown.format(ValueRadix::UnsignedDec, false), "0x5X");
        assert_eq!(unknown.format(ValueRadix::SignedDec, true), "0x5X");
        assert_eq!(unknown.format(ValueRadix::Analog, false), "0x5X");

        let high_z = SignalValueKind::Bits("zzzzzzzz".to_owned());
        assert!(!high_z.has_x());
        assert!(high_z.has_z());
        assert!(high_z.is_all_z());
        assert!(!high_z.is_two_state());
        assert_eq!(high_z.format(ValueRadix::Hex, false), "0xZZ");

        // Partial-Z nibble formats as lowercase `z`; mixed `xz` nibble formats as `X`.
        let partial_and_mixed = SignalValueKind::Bits("01z0xz01".to_owned());
        assert!(partial_and_mixed.has_x());
        assert!(partial_and_mixed.has_z());
        assert!(!partial_and_mixed.is_all_z());
        assert_eq!(partial_and_mixed.format(ValueRadix::Hex, false), "0xzX");
    }

    #[test]
    fn bit_state_and_signal_value_kind_helpers_cover_all_variants() {
        assert_eq!(BitState::from_char('0'), BitState::Zero);
        assert_eq!(BitState::from_char('l'), BitState::Zero);
        assert_eq!(BitState::from_char('L'), BitState::Zero);
        assert_eq!(BitState::from_char('1'), BitState::One);
        assert_eq!(BitState::from_char('h'), BitState::One);
        assert_eq!(BitState::from_char('H'), BitState::One);
        assert_eq!(BitState::from_char('z'), BitState::Z);
        assert_eq!(BitState::from_char('Z'), BitState::Z);
        assert_eq!(BitState::from_char('x'), BitState::X);
        assert_eq!(BitState::from_char('?'), BitState::X);

        let bit_zero = SignalValueKind::Bit(BitState::Zero);
        let bit_one = SignalValueKind::Bit(BitState::One);
        let bit_x = SignalValueKind::Bit(BitState::X);
        let bit_z = SignalValueKind::Bit(BitState::Z);
        assert!(bit_zero.is_two_state());
        assert!(bit_one.is_two_state());
        assert!(bit_x.has_x());
        assert!(!bit_x.is_two_state());
        assert!(bit_z.has_z());
        assert!(bit_z.is_all_z());
        assert_eq!(bit_zero.to_f64(false), Some(0.0));
        assert_eq!(bit_one.to_f64(false), Some(1.0));
        assert_eq!(bit_x.to_f64(false), None);
        assert_eq!(bit_z.to_f64(false), None);
        assert_eq!(bit_one.format(ValueRadix::Hex, false), "1");

        let real = SignalValueKind::Real(3.125);
        assert!(real.is_two_state());
        assert!(!real.has_x());
        assert!(!real.has_z());
        assert_eq!(real.to_f64(false), Some(3.125));
        assert_eq!(real.format(ValueRadix::Hex, false), "3.1250");

        let text = SignalValueKind::Text("IDLE".to_owned());
        assert!(!text.is_two_state());
        assert_eq!(text.to_f64(false), None);
        assert_eq!(text.format(ValueRadix::Hex, false), "IDLE");

        let empty = SignalValueKind::Bits(String::new());
        assert!(!empty.is_all_z());
        assert_eq!(empty.to_f64(false), None);
        assert_eq!(empty.format(ValueRadix::Hex, false), "");

        // >64-bit unsigned and signed conversion to f64.
        let big_unsigned = SignalValueKind::Bits(format!("1{}", "0".repeat(64)));
        assert_eq!(big_unsigned.to_f64(false), Some(2f64.powi(64)));
        let big_signed = SignalValueKind::Bits("1".repeat(70));
        assert_eq!(big_signed.to_f64(true), Some(-1.0));
    }

    #[test]
    fn wave_signal_queries_value_at_edges_and_numeric_range() {
        let empty = make_signal("empty", 1, false, false, Vec::new());
        assert_eq!(empty.value_at(0), None);
        assert_eq!(empty.prev_edge(10), None);
        assert_eq!(empty.next_edge(0), None);
        assert_eq!(empty.numeric_range(), None);

        let sig = make_signal(
            "bus",
            8,
            true,
            false,
            vec![
                Transition {
                    time_ps: 10,
                    value: SignalValueKind::Bits("11111100".to_owned()), // -4
                },
                Transition {
                    time_ps: 20,
                    value: SignalValueKind::Bits("xxxxxxxx".to_owned()),
                },
                Transition {
                    time_ps: 30,
                    value: SignalValueKind::Bits("00000111".to_owned()), // 7
                },
            ],
        );
        assert_eq!(sig.value_at(9), None);
        assert_eq!(sig.value_at(10), Some(&sig.transitions[0].value));
        assert_eq!(sig.value_at(15), Some(&sig.transitions[0].value));
        assert_eq!(sig.value_at(20), Some(&sig.transitions[1].value));
        assert_eq!(sig.value_at(100), Some(&sig.transitions[2].value));

        assert_eq!(sig.prev_edge(10), None);
        assert_eq!(sig.prev_edge(11), Some(10));
        assert_eq!(sig.prev_edge(20), Some(10));
        assert_eq!(sig.prev_edge(31), Some(30));

        assert_eq!(sig.next_edge(0), Some(10));
        assert_eq!(sig.next_edge(10), Some(20));
        assert_eq!(sig.next_edge(25), Some(30));
        assert_eq!(sig.next_edge(30), None);

        assert_eq!(sig.numeric_range(), Some((-4.0, 7.0)));

        let unsigned_sig = make_signal("u", 8, false, false, sig.transitions.clone());
        assert_eq!(unsigned_sig.numeric_range(), Some((7.0, 252.0)));

        let bit_sig = make_signal(
            "b",
            1,
            false,
            false,
            vec![
                Transition {
                    time_ps: 0,
                    value: SignalValueKind::Bit(BitState::Z),
                },
                Transition {
                    time_ps: 5,
                    value: SignalValueKind::Bit(BitState::One),
                },
                Transition {
                    time_ps: 10,
                    value: SignalValueKind::Bit(BitState::Zero),
                },
            ],
        );
        assert_eq!(bit_sig.numeric_range(), Some((0.0, 1.0)));

        let real_sig = make_signal(
            "r",
            64,
            false,
            false,
            vec![
                Transition {
                    time_ps: 0,
                    value: SignalValueKind::Real(f64::NAN),
                },
                Transition {
                    time_ps: 5,
                    value: SignalValueKind::Real(-2.5),
                },
                Transition {
                    time_ps: 10,
                    value: SignalValueKind::Real(f64::INFINITY),
                },
                Transition {
                    time_ps: 15,
                    value: SignalValueKind::Real(4.25),
                },
            ],
        );
        assert_eq!(real_sig.numeric_range(), Some((-2.5, 4.25)));

        let all_x = make_signal(
            "x",
            4,
            false,
            false,
            vec![Transition {
                time_ps: 0,
                value: SignalValueKind::Bits("xxxx".to_owned()),
            }],
        );
        assert_eq!(all_x.numeric_range(), None);
    }

    #[test]
    fn layout_struct_and_array_expansion_and_bit_slicing_cover_edge_cases() {
        assert_eq!(normalize_bit_width("101", 3), "101");
        assert_eq!(normalize_bit_width("101", 5), "00101");
        assert_eq!(normalize_bit_width("110101", 4), "0101");

        // Struct with 1-bit flag (lsb 0), zero-width field (skipped), 4-bit signed field (lsb 1),
        // and nested 2x2-bit array (lsb 5). Total = 9 bits.
        let parent_transitions = vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::Bits("100111101".to_owned()),
            },
            // Only the flag changes (bit 0: 1 -> 0); upper bits stay identical to test dedup.
            Transition {
                time_ps: 10,
                value: SignalValueKind::Bits("100111100".to_owned()),
            },
        ];
        let layout = Layout::Struct {
            members: vec![
                ("flag".to_owned(), 0, 1, false, Layout::Bits),
                ("empty".to_owned(), 1, 0, false, Layout::Bits),
                ("delta".to_owned(), 1, 4, true, Layout::Bits),
                (
                    "pair".to_owned(),
                    5,
                    4,
                    false,
                    Layout::Array {
                        len: 2,
                        stride: 2,
                        elem: Box::new(Layout::Bits),
                    },
                ),
            ],
        };

        let children = expand_layout_children(
            "ports/pkt",
            "top.pkt",
            "pkt",
            &layout,
            0,
            9,
            false,
            SignalRole::Output,
            &parent_transitions,
        );
        assert_eq!(children.len(), 3);
        assert_eq!(children[0].name, "flag");
        assert_eq!(children[0].transitions.len(), 2);
        assert_eq!(
            children[0].transitions[0].value,
            SignalValueKind::Bit(BitState::One)
        );
        assert_eq!(
            children[0].transitions[1].value,
            SignalValueKind::Bit(BitState::Zero)
        );

        // `delta` didn't change at t=10, so slice_transitions deduplicates it to 1 transition.
        assert_eq!(children[1].name, "delta");
        assert!(children[1].signed);
        assert_eq!(children[1].default_radix, ValueRadix::SignedDec);
        assert_eq!(children[1].transitions.len(), 1);
        assert_eq!(
            children[1].transitions[0].value,
            SignalValueKind::Bits("1110".to_owned())
        );

        assert_eq!(children[2].name, "pair");
        assert_eq!(children[2].children.len(), 2);
        assert_eq!(
            children[2].children[0].transitions[0].value,
            SignalValueKind::Bits("01".to_owned())
        );
        assert_eq!(
            children[2].children[1].transitions[0].value,
            SignalValueKind::Bits("10".to_owned())
        );

        // Array edge cases: len == 0, stride == 0, len > 32 -> no children.
        for degenerate in [
            Layout::Array {
                len: 0,
                stride: 4,
                elem: Box::new(Layout::Bits),
            },
            Layout::Array {
                len: 2,
                stride: 0,
                elem: Box::new(Layout::Bits),
            },
            Layout::Array {
                len: MAX_EXPANDED_ARRAY_ELEMS + 1,
                stride: 1,
                elem: Box::new(Layout::Bits),
            },
        ] {
            assert!(
                expand_layout_children(
                    "p",
                    "top.p",
                    "p",
                    &degenerate,
                    0,
                    64,
                    false,
                    SignalRole::Output,
                    &parent_transitions,
                )
                .is_empty()
            );
        }

        // Array with stride == 1 produces Bit values, and signed propagates to Bits elements.
        let bit_array = Layout::Array {
            len: 2,
            stride: 1,
            elem: Box::new(Layout::Bits),
        };
        let bit_children = expand_layout_children(
            "p",
            "top.p",
            "p",
            &bit_array,
            0,
            2,
            true,
            SignalRole::Input,
            &[Transition {
                time_ps: 0,
                value: SignalValueKind::Bits("10".to_owned()),
            }],
        );
        assert_eq!(bit_children.len(), 2);
        assert!(bit_children[0].signed);
        assert_eq!(
            bit_children[0].transitions[0].value,
            SignalValueKind::Bit(BitState::Zero)
        );
        assert_eq!(
            bit_children[1].transitions[0].value,
            SignalValueKind::Bit(BitState::One)
        );

        // Out-of-bounds slice returns empty.
        assert!(slice_transitions(&parent_transitions, 9, 8, 2).is_empty());
        assert!(slice_transitions(&parent_transitions, 9, 0, 0).is_empty());
    }

    #[test]
    fn loaded_waveform_from_groups_clamps_duration_prunes_empty_and_finds_nested_clock() {
        let clock_transitions = vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::Bit(BitState::Zero),
            },
            Transition {
                time_ps: 5,
                value: SignalValueKind::Bit(BitState::One),
            },
            Transition {
                time_ps: 10,
                value: SignalValueKind::Bit(BitState::Zero),
            },
            Transition {
                time_ps: 15,
                value: SignalValueKind::Bit(BitState::One),
            },
        ];
        let nested_clk = make_signal("clk", 1, false, true, clock_transitions);
        let groups = vec![
            WaveGroup {
                id: "empty".to_owned(),
                label: "Empty".to_owned(),
                default_expanded: false,
                signals: Vec::new(),
                subgroups: Vec::new(),
            },
            WaveGroup {
                id: "parent".to_owned(),
                label: "Parent".to_owned(),
                default_expanded: true,
                signals: Vec::new(),
                subgroups: vec![WaveGroup {
                    id: "parent/child".to_owned(),
                    label: "Child".to_owned(),
                    default_expanded: false,
                    signals: vec![nested_clk],
                    subgroups: Vec::new(),
                }],
            },
        ];
        let wave = LoadedWaveform::from_groups(0, groups);
        assert_eq!(wave.duration_ps, 1);
        assert_eq!(wave.groups.len(), 1);
        assert_eq!(wave.groups[0].id, "parent");
        assert_eq!(wave.clock_period_ps, Some(10));
        assert_eq!(wave.clock_rising_edges_ps, vec![5, 15]);

        let no_clock = LoadedWaveform::from_groups(
            100,
            vec![WaveGroup {
                id: "g".to_owned(),
                label: "G".to_owned(),
                default_expanded: true,
                signals: vec![make_signal("data", 8, false, false, Vec::new())],
                subgroups: Vec::new(),
            }],
        );
        assert_eq!(no_clock.clock_period_ps, None);
        assert!(no_clock.clock_rising_edges_ps.is_empty());
    }

    #[test]
    fn clock_detection_and_rising_edge_helpers_handle_periodic_non_periodic_and_x_transitions() {
        let periodic: Vec<Transition> = (0..8)
            .map(|i| Transition {
                time_ps: i * 5,
                value: SignalValueKind::Bit(if i % 2 == 0 {
                    BitState::Zero
                } else {
                    BitState::One
                }),
            })
            .collect();
        // Periodic signal with non-clock name is still detected as a clock.
        assert!(is_clock_signal("osc_out", &periodic));
        // Too few edges -> not a clock.
        assert!(!is_clock_signal("clk", &periodic[..3]));
        // Multi-bit transitions -> not a clock.
        let multibit: Vec<Transition> = (0..8)
            .map(|i| Transition {
                time_ps: i * 5,
                value: SignalValueKind::Bits(format!("{:02b}", i % 2)),
            })
            .collect();
        assert!(!is_clock_signal("clk", &multibit));

        // Non-periodic toggles on non-clock-named signal are rejected.
        let aperiodic = [0, 2, 10, 11, 50, 55, 120, 130]
            .into_iter()
            .enumerate()
            .map(|(i, time_ps)| Transition {
                time_ps,
                value: SignalValueKind::Bit(if i % 2 == 0 {
                    BitState::Zero
                } else {
                    BitState::One
                }),
            })
            .collect::<Vec<_>>();
        assert!(!is_clock_signal("data_valid", &aperiodic));

        // extract_rising_edges ignores X -> 1 and counts only 0 -> 1.
        let with_x = vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::Bit(BitState::X),
            },
            Transition {
                time_ps: 5,
                value: SignalValueKind::Bit(BitState::One),
            },
            Transition {
                time_ps: 10,
                value: SignalValueKind::Bit(BitState::Zero),
            },
            Transition {
                time_ps: 15,
                value: SignalValueKind::Bit(BitState::One),
            },
            Transition {
                time_ps: 20,
                value: SignalValueKind::Bit(BitState::Zero),
            },
            Transition {
                time_ps: 25,
                value: SignalValueKind::Bit(BitState::One),
            },
            Transition {
                time_ps: 30,
                value: SignalValueKind::Bit(BitState::Zero),
            },
            Transition {
                time_ps: 55,
                value: SignalValueKind::Bit(BitState::One),
            },
            Transition {
                time_ps: 60,
                value: SignalValueKind::Bit(BitState::Zero),
            },
            Transition {
                time_ps: 65,
                value: SignalValueKind::Bit(BitState::One),
            },
        ];
        assert_eq!(extract_rising_edges(&with_x), vec![15, 25, 55, 65]);
        // Periods between rising edges: [10, 30, 10] -> median is 10.
        assert_eq!(detect_clock_period_ps(&with_x), Some(10));
        // Fewer than 2 rising edges -> None.
        assert_eq!(detect_clock_period_ps(&with_x[..4]), None);
    }

    #[test]
    fn loads_vcd_and_unwraps_top_scope() {
        let vcd = TempVcd::write("sample.vcd", COUNTER_VCD);
        let ports = counter_ports();
        let loaded = load_waveform(
            vcd.path(),
            &WaveformLoadOptions {
                style: ScopeStyle::Dut,
                target_module: Some("counter"),
                ports: &ports,
                name_map: None,
                sim_time_ps_hint: 30_000,
            },
        )
        .unwrap();

        assert_eq!(loaded.duration_ps, 30_000);
        let ports_group = &loaded.groups[0];
        assert_eq!(ports_group.label, "Ports");
        assert!(ports_group.default_expanded);
        assert_eq!(ports_group.signals.len(), 3);
        assert_eq!(ports_group.signals[0].full_path, "counter.clk");
    }

    #[test]
    fn detects_clock_period_and_rising_edges_from_vcd() {
        let vcd = TempVcd::write("clock.vcd", COUNTER_VCD);
        let ports = counter_ports();
        let loaded = load_waveform(
            vcd.path(),
            &WaveformLoadOptions {
                style: ScopeStyle::Dut,
                target_module: Some("counter"),
                ports: &ports,
                name_map: None,
                sim_time_ps_hint: 30_000,
            },
        )
        .unwrap();

        assert_eq!(loaded.clock_period_ps, Some(10_000));
        assert_eq!(loaded.clock_rising_edges_ps, vec![5_000, 15_000, 25_000]);
        assert!(loaded.groups[0].signals[0].is_clock);
        assert_eq!(loaded.groups[0].signals[0].role, SignalRole::Clock);
    }

    #[test]
    fn expands_array_port_layout_and_slices_element_transitions() {
        let vcd = TempVcd::write("array.vcd", COUNTER_VCD);
        let ports = counter_ports();
        let loaded = load_waveform(
            vcd.path(),
            &WaveformLoadOptions {
                style: ScopeStyle::Dut,
                target_module: Some("counter"),
                ports: &ports,
                name_map: None,
                sim_time_ps_hint: 30_000,
            },
        )
        .unwrap();

        let grid = &loaded.groups[0].signals[2];
        assert_eq!(grid.children.len(), 2);
        assert_eq!(grid.children[0].name, "grid[0]");
        assert_eq!(grid.children[1].name, "grid[1]");
        assert_eq!(
            grid.children[0]
                .value_at(10_000)
                .unwrap()
                .format(ValueRadix::Hex, false),
            "0x02"
        );
        assert_eq!(
            grid.children[1]
                .value_at(10_000)
                .unwrap()
                .format(ValueRadix::Hex, false),
            "0x01"
        );
    }

    #[test]
    fn maps_internal_signal_names_and_pairs_dff_d_under_q() {
        let vcd = TempVcd::write("dff.vcd", COUNTER_VCD);
        let ports = counter_ports();
        let name_map = counter_name_map();
        let loaded = load_waveform(
            vcd.path(),
            &WaveformLoadOptions {
                style: ScopeStyle::Dut,
                target_module: Some("counter"),
                ports: &ports,
                name_map: Some(&name_map),
                sim_time_ps_hint: 30_000,
            },
        )
        .unwrap();

        let internal = &loaded.groups[1];
        assert_eq!(internal.label, "Internal (DFF / Sig)");
        assert!(!internal.default_expanded);
        assert_eq!(internal.signals.len(), 1);
        assert_eq!(internal.signals[0].name, "ctr.q");
        assert_eq!(internal.signals[0].children.len(), 1);
        assert_eq!(internal.signals[0].children[0].name, "ctr.d");
    }

    #[test]
    fn unwraps_verilator_sv_dump_wrapper_for_sv_benches() {
        let vcd = TempVcd::write(
            "sv_tb.vcd",
            r#"$timescale 1ns $end
$scope module TOP $end
$scope module alchitry_sv_dump $end
$scope module tb $end
$var wire 1 ! clk $end
$var wire 1 " done $end
$scope module dut $end
$var wire 4 # D_ctr_q $end
$upscope $end
$upscope $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
0!
0"
b0000 #
#5
1!
#10
0!
1"
b0001 #
"#,
        );

        let loaded = load_waveform(
            vcd.path(),
            &WaveformLoadOptions {
                style: ScopeStyle::Testbench,
                target_module: Some("counter_tb"),
                ports: &[],
                name_map: None,
                sim_time_ps_hint: 10_000,
            },
        )
        .unwrap();

        assert_eq!(loaded.groups[0].label, "Testbench (tb)");
        assert_eq!(loaded.groups[0].signals.len(), 2);
        assert_eq!(loaded.groups[1].label, "dut");
        assert_eq!(loaded.groups[1].signals.len(), 1);
    }

    #[test]
    fn load_waveform_reports_errors_for_missing_corrupt_and_empty_scope_files() {
        let missing = PathBuf::from("/tmp/alchitry-nonexistent-waveform-does-not-exist.vcd");
        assert!(load_waveform(&missing, &WaveformLoadOptions::default()).is_err());

        let corrupt = TempVcd::write("corrupt.vcd", b"not a valid vcd or fst binary\x00\xff");
        assert!(load_waveform(corrupt.path(), &WaveformLoadOptions::default()).is_err());

        let no_scopes = TempVcd::write("empty.vcd", "$timescale 1ns $end\n$enddefinitions $end\n");
        let err = load_waveform(no_scopes.path(), &WaveformLoadOptions::default()).unwrap_err();
        assert!(err.contains("no signal scopes"), "unexpected error: {err}");
    }

    #[test]
    fn load_waveform_collapses_deltas_filters_duplicates_and_decodes_real_and_string_vars() {
        let vcd = TempVcd::write(
            "types.vcd",
            r#"$timescale 1ns $end
$scope module dut $end
$var wire 4 ! val $end
$var real 64 " temp $end
$var string 1 # state $end
$var wire 1 $ __Vcellinp__clk $end
$var wire 1 % _MP_width $end
$upscope $end
$enddefinitions $end
#0
b0001 !
b0010 !
r1.5 "
sIDLE #
0$
0%
#10
b0010 !
r2.25 "
sRUN #
#20
b0011 !
"#,
        );

        let loaded = load_waveform(
            vcd.path(),
            &WaveformLoadOptions {
                style: ScopeStyle::Dut,
                target_module: Some("dut"),
                ports: &[],
                name_map: None,
                sim_time_ps_hint: 0,
            },
        )
        .unwrap();

        assert_eq!(loaded.groups[0].label, "Signals (dut)");
        let signals = &loaded.groups[0].signals;
        // Internal simulator vars `__V...` and `_MP_...` must be filtered out.
        assert_eq!(signals.len(), 3);

        let val = &signals[0];
        assert_eq!(val.name, "val");
        // Delta at #0 collapses to b0010, consecutive duplicate at #10 is filtered, leaving #0 and #20.
        assert_eq!(val.transitions.len(), 2);
        assert_eq!(val.transitions[0].time_ps, 0);
        assert_eq!(
            val.transitions[0].value,
            SignalValueKind::Bits("0010".to_owned())
        );
        assert_eq!(val.transitions[1].time_ps, 20_000);
        assert_eq!(
            val.transitions[1].value,
            SignalValueKind::Bits("0011".to_owned())
        );

        let temp = &signals[1];
        assert_eq!(temp.transitions[0].value, SignalValueKind::Real(1.5));
        assert_eq!(temp.transitions[1].value, SignalValueKind::Real(2.25));

        let state = &signals[2];
        assert_eq!(
            state.transitions[0].value,
            SignalValueKind::Text("IDLE".to_owned())
        );
        assert_eq!(
            state.transitions[1].value,
            SignalValueKind::Text("RUN".to_owned())
        );
    }

    #[test]
    fn root_scope_selection_skips_glbl_and_unit_and_respects_target_module() {
        let vcd = TempVcd::write(
            "multi_top.vcd",
            r#"$timescale 1ns $end
$scope module glbl $end
$var wire 1 ! GSR $end
$upscope $end
$scope module $unit $end
$var wire 1 " helper $end
$upscope $end
$scope module alpha $end
$var wire 1 # a $end
$upscope $end
$scope module beta $end
$var wire 1 $ b $end
$upscope $end
$enddefinitions $end
#0
0!
0"
1#
0$
"#,
        );

        // Without target_module, `glbl` and `$unit` are skipped in favor of `alpha`.
        let default_root = load_waveform(vcd.path(), &WaveformLoadOptions::default()).unwrap();
        assert_eq!(default_root.groups[0].label, "Signals (alpha)");

        // Explicit target_module selects `beta`.
        let targeted = load_waveform(
            vcd.path(),
            &WaveformLoadOptions {
                target_module: Some("beta"),
                ..WaveformLoadOptions::default()
            },
        )
        .unwrap();
        assert_eq!(targeted.groups[0].label, "Signals (beta)");
    }

    #[test]
    fn dut_submodules_testbench_auto_expand_and_unpaired_dff_d_visibility() {
        let vcd = TempVcd::write(
            "hierarchy.vcd",
            r#"$timescale 1ns $end
$scope module tb $end
$scope module dut $end
$var wire 4 ! D_orphan_d $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
b0101 !
"#,
        );
        let name_map = NameMap {
            modules: vec![lucid_sv::ModuleName {
                lucid_module: "dut".to_owned(),
                lucid_file: "dut.luc".to_owned(),
                sv_module: "dut".to_owned(),
                sv_file: "dut.sv".to_owned(),
                signals: vec![SignalName {
                    lucid_name: "orphan.d".to_owned(),
                    sv_name: "D_orphan_d".to_owned(),
                    kind: "DffD".to_owned(),
                    start: 0,
                    end: 8,
                    shape: None,
                    dims: Vec::new(),
                }],
                instances: Vec::new(),
                timing_constraints: Vec::new(),
            }],
        };

        // Testbench with empty top auto-expands its first child DUT group, and unpaired `.d` remains visible.
        let tb_wave = load_waveform(
            vcd.path(),
            &WaveformLoadOptions {
                style: ScopeStyle::Testbench,
                target_module: Some("tb"),
                ports: &[],
                name_map: Some(&name_map),
                sim_time_ps_hint: 10_000,
            },
        )
        .unwrap();
        assert_eq!(tb_wave.groups.len(), 1);
        assert_eq!(tb_wave.groups[0].label, "dut");
        assert!(tb_wave.groups[0].default_expanded);
        assert_eq!(tb_wave.groups[0].signals.len(), 1);
        assert_eq!(tb_wave.groups[0].signals[0].name, "orphan.d");

        // ScopeStyle::Dut with empty ports places child scopes inside a collapsed `Submodules` group.
        let dut_wave = load_waveform(
            vcd.path(),
            &WaveformLoadOptions {
                style: ScopeStyle::Dut,
                target_module: Some("tb"),
                ports: &[],
                name_map: Some(&name_map),
                sim_time_ps_hint: 10_000,
            },
        )
        .unwrap();
        assert_eq!(dut_wave.groups.len(), 1);
        assert_eq!(dut_wave.groups[0].label, "Submodules");
        assert!(!dut_wave.groups[0].default_expanded);
        assert_eq!(dut_wave.groups[0].subgroups[0].label, "dut");
    }

    #[test]
    fn port_shape_and_layout_round_trip_through_json() {
        let shape = PortShape {
            lucid_name: "frame".to_owned(),
            sv_name: "M_frame".to_owned(),
            direction: "output".to_owned(),
            signed: false,
            bits: 24,
            layout: Layout::Array {
                len: 2,
                stride: 12,
                elem: Box::new(Layout::Struct {
                    members: vec![
                        ("valid".to_owned(), 0, 1, false, Layout::Bits),
                        ("sample".to_owned(), 1, 11, true, Layout::Bits),
                    ],
                }),
            },
        };
        let json = serde_json::to_string(&shape).unwrap();
        assert!(json.contains("\"kind\":\"array\""));
        assert!(json.contains("\"kind\":\"struct\""));
        assert!(json.contains("\"kind\":\"bits\""));
        let decoded: PortShape = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, shape);
    }

    #[test]
    fn enum_state_table_decodes_and_looks_up_states() {
        let table = EnumStateTable::new(
            "States",
            vec![
                (0, "IDLE".to_owned()),
                (1, "START_BIT".to_owned()),
                (2, "DATA".to_owned()),
                (3, "STOP_BIT".to_owned()),
            ],
        );

        let v0 = SignalValueKind::Bits("00".to_owned());
        let v2 = SignalValueKind::Bits("10".to_owned());
        let vx = SignalValueKind::Bits("1x".to_owned());
        let v_unknown = SignalValueKind::Bits("101".to_owned());

        assert_eq!(
            v0.format_with_enum(ValueRadix::Enum, false, Some(&table)),
            "IDLE"
        );
        assert_eq!(
            v2.format_with_enum(ValueRadix::Enum, false, Some(&table)),
            "DATA"
        );
        assert_eq!(
            v2.format_with_enum(ValueRadix::Hex, false, Some(&table)),
            "0x2"
        );
        assert_eq!(
            v2.format_with_enum(ValueRadix::UnsignedDec, false, Some(&table)),
            "2"
        );
        // X/Z or unmapped integer values gracefully fall back to numeric formatting.
        assert_eq!(
            vx.format_with_enum(ValueRadix::Enum, false, Some(&table)),
            "0xX"
        );
        assert_eq!(
            v_unknown.format_with_enum(ValueRadix::Enum, false, Some(&table)),
            "5"
        );
        // 1-bit 2-state FSM values decode cleanly too.
        assert_eq!(
            SignalValueKind::Bit(BitState::One).format_with_enum(
                ValueRadix::Enum,
                false,
                Some(&table)
            ),
            "START_BIT"
        );

        assert_eq!(table.lookup_name("DATA"), Some(2));
        assert_eq!(table.lookup_name("start_bit"), Some(1));
        assert_eq!(table.lookup_name("States.STOP_BIT"), Some(3));
        assert_eq!(table.lookup_name("Other.IDLE"), None);
        assert_eq!(table.lookup_name("UNKNOWN"), None);
    }

    #[test]
    fn value_search_parses_hex_bin_dec_signed_bits_and_fsm_names() {
        let table = EnumStateTable::new(
            "State",
            vec![
                (0, "IDLE".to_owned()),
                (1, "TX_BYTE".to_owned()),
                (2, "DONE".to_owned()),
            ],
        );

        assert_eq!(parse_value_query("   ", Some(&table)), None);
        assert_eq!(
            parse_value_query("0x1A", None),
            Some(ValueSearchQuery::Unsigned(BigUint::from(0x1Au32)))
        );
        assert_eq!(
            parse_value_query("0b1010", None),
            Some(ValueSearchQuery::Unsigned(BigUint::from(10u32)))
        );
        assert_eq!(
            parse_value_query("42", None),
            Some(ValueSearchQuery::Unsigned(BigUint::from(42u32)))
        );
        assert_eq!(
            parse_value_query("-5", None),
            Some(ValueSearchQuery::Signed(BigInt::from(-5)))
        );
        assert_eq!(
            parse_value_query("X", None),
            Some(ValueSearchQuery::FourState(BitState::X))
        );
        assert_eq!(
            parse_value_query("z", None),
            Some(ValueSearchQuery::FourState(BitState::Z))
        );
        assert_eq!(
            parse_value_query("tx_byte", Some(&table)),
            Some(ValueSearchQuery::Unsigned(BigUint::from(1u32)))
        );
        assert_eq!(
            parse_value_query("State.DONE", Some(&table)),
            Some(ValueSearchQuery::Unsigned(BigUint::from(2u32)))
        );
        assert_eq!(
            parse_value_query("0b10x1", None),
            Some(ValueSearchQuery::BitPattern("10x1".to_owned()))
        );

        let sig = make_signal(
            "state.q",
            4,
            false,
            false,
            vec![
                Transition {
                    time_ps: 0,
                    value: SignalValueKind::Bits("0000".to_owned()),
                },
                Transition {
                    time_ps: 10_000,
                    value: SignalValueKind::Bits("0001".to_owned()),
                },
                Transition {
                    time_ps: 20_000,
                    value: SignalValueKind::Bits("0010".to_owned()),
                },
                Transition {
                    time_ps: 30_000,
                    value: SignalValueKind::Bits("0001".to_owned()),
                },
                Transition {
                    time_ps: 40_000,
                    value: SignalValueKind::Bits("10x1".to_owned()),
                },
                Transition {
                    time_ps: 50_000,
                    value: SignalValueKind::Bits("zzzz".to_owned()),
                },
            ],
        );

        let q_tx = parse_value_query("TX_BYTE", Some(&table)).unwrap();
        assert_eq!(sig.matching_transitions(&q_tx), vec![10_000, 30_000]);
        assert_eq!(sig.next_value_match(0, &q_tx), Some(10_000));
        assert_eq!(sig.next_value_match(10_000, &q_tx), Some(30_000));
        assert_eq!(sig.next_value_match(30_000, &q_tx), None);
        assert_eq!(sig.prev_value_match(35_000, &q_tx), Some(30_000));
        assert_eq!(sig.prev_value_match(30_000, &q_tx), Some(10_000));
        assert_eq!(sig.prev_value_match(10_000, &q_tx), None);

        let q_hex = parse_value_query("0x2", None).unwrap();
        assert_eq!(sig.matching_transitions(&q_hex), vec![20_000]);

        let q_x = parse_value_query("X", None).unwrap();
        assert_eq!(sig.matching_transitions(&q_x), vec![40_000]);

        let q_z = parse_value_query("Z", None).unwrap();
        assert_eq!(sig.matching_transitions(&q_z), vec![50_000]);

        let q_pat = parse_value_query("0b10x1", None).unwrap();
        assert_eq!(sig.matching_transitions(&q_pat), vec![40_000]);

        // Signed negative search on signed bus.
        let signed_sig = make_signal(
            "delta",
            8,
            true,
            false,
            vec![
                Transition {
                    time_ps: 0,
                    value: SignalValueKind::Bits("00000101".to_owned()), // +5
                },
                Transition {
                    time_ps: 10_000,
                    value: SignalValueKind::Bits("11111011".to_owned()), // -5
                },
            ],
        );
        let q_neg = parse_value_query("-5", None).unwrap();
        assert_eq!(signed_sig.matching_transitions(&q_neg), vec![10_000]);
    }

    #[test]
    fn loaded_waveform_from_hardware_capture_builds_transitions_trigger_and_overflow_gaps() {
        let specs = vec![
            HardwareSignalSpec {
                name: "flag".to_owned(),
                full_path: "top.flag".to_owned(),
                lsb: 0,
                width: 1,
                signed: false,
                default_radix: ValueRadix::Binary,
            },
            HardwareSignalSpec {
                name: "ctr".to_owned(),
                full_path: "top.ctr".to_owned(),
                lsb: 1,
                width: 4,
                signed: false,
                default_radix: ValueRadix::Hex,
            },
        ];
        // Cycles 100..=103:
        // 100: flag=0, ctr=0x1
        // 101: flag=0, ctr=0x2  (flag unchanged -> no duplicate transition)
        // 102: flag=1, ctr=0x2  (ctr unchanged -> no duplicate transition; trigger here!)
        // 103: flag=1, ctr=0xF
        let s0 = [0x02u32];
        let s1 = [0x04u32];
        let s2 = [0x05u32];
        let s3 = [0x1Fu32];
        let samples: Vec<(u64, &[u32])> = vec![(100, &s0), (101, &s1), (102, &s2), (103, &s3)];
        let gaps = vec![OverflowGap {
            start_time_ps: 20_000,
            end_time_ps: 30_000,
            dropped_cycles: 7,
        }];

        let wf = LoadedWaveform::from_hardware_capture(&specs, &samples, 10_000, Some(102), gaps);
        assert_eq!(wf.duration_ps, 40_000);
        assert_eq!(wf.clock_period_ps, Some(10_000));
        assert_eq!(wf.clock_rising_edges_ps, vec![0, 10_000, 20_000, 30_000]);
        assert_eq!(
            wf.trigger_marker,
            Some(TriggerMarker {
                time_ps: 20_000,
                label: Some("Trigger".to_owned()),
            })
        );
        assert_eq!(wf.overflow_gaps.len(), 1);
        assert_eq!(wf.overflow_gaps[0].dropped_cycles, 7);

        let sigs = &wf.groups[0].signals;
        assert_eq!(sigs.len(), 2);
        assert_eq!(sigs[0].transitions.len(), 2); // 0 at t=0, 1 at t=20_000
        assert_eq!(sigs[0].transitions[1].time_ps, 20_000);
        assert_eq!(
            sigs[0].transitions[1].value,
            SignalValueKind::Bit(BitState::One)
        );
        assert_eq!(sigs[1].transitions.len(), 3); // 0001, 0010, 1111
        assert_eq!(
            sigs[1].transitions[2].value,
            SignalValueKind::Bits("1111".to_owned())
        );
    }

    #[test]
    fn from_hardware_capture_handles_u64_max_span_out_of_window_trigger_and_unsorted_samples() {
        let specs = vec![HardwareSignalSpec {
            name: "sig".to_owned(),
            full_path: "top.sig".to_owned(),
            lsb: 0,
            width: 1,
            signed: false,
            default_radix: ValueRadix::Binary,
        }];
        let s0 = [0u32];
        let s1 = [1u32];

        // 1. Empty samples must not fabricate non-empty signal groups with 0 transitions
        let empty_wf =
            LoadedWaveform::from_hardware_capture(&specs, &[], 10_000, Some(5), Vec::new());
        assert!(empty_wf.groups.is_empty());
        assert_eq!(empty_wf.trigger_marker, None);

        // 2. Full u64::MAX cycle span must not panic with `+ 1` overflow
        let max_samples: Vec<(u64, &[u32])> = vec![(0, &s0), (u64::MAX, &s1)];
        let max_wf = LoadedWaveform::from_hardware_capture(&specs, &max_samples, 1, None, vec![]);
        assert_eq!(max_wf.duration_ps, u64::MAX);

        // 3. Out-of-window trigger_cycle (before first_cycle or after last_cycle) must be None,
        //    not clamped to time_ps = 0!
        let win_samples: Vec<(u64, &[u32])> = vec![(100, &s0), (101, &s1)];
        let before_wf =
            LoadedWaveform::from_hardware_capture(&specs, &win_samples, 10_000, Some(50), vec![]);
        assert_eq!(before_wf.trigger_marker, None);
        let after_wf =
            LoadedWaveform::from_hardware_capture(&specs, &win_samples, 10_000, Some(200), vec![]);
        assert_eq!(after_wf.trigger_marker, None);

        // 4. Unsorted and duplicate cycles must produce strictly increasing transition timestamps
        let unsorted: Vec<(u64, &[u32])> = vec![(20, &s1), (10, &s0), (10, &s1)];
        let sorted_wf =
            LoadedWaveform::from_hardware_capture(&specs, &unsorted, 10_000, None, vec![]);
        let tr = &sorted_wf.groups[0].signals[0].transitions;
        assert!(
            tr.windows(2).all(|w| w[0].time_ps < w[1].time_ps),
            "transitions must have strictly increasing time_ps: {tr:?}"
        );
    }

    #[test]
    fn expands_multibit_signal_into_individual_bit_traces_with_dedup_and_4state() {
        let bus = WaveSignal {
            id: "ports/bus".to_owned(),
            name: "bus".to_owned(),
            full_path: "top.bus".to_owned(),
            bits: 4,
            signed: false,
            role: SignalRole::Output,
            is_clock: false,
            is_static: false,
            default_radix: ValueRadix::Hex,
            transitions: vec![
                Transition {
                    time_ps: 0,
                    value: SignalValueKind::Bits("01x1".to_owned()),
                },
                Transition {
                    time_ps: 10,
                    value: SignalValueKind::Bits("z101".to_owned()),
                },
                Transition {
                    time_ps: 20,
                    value: SignalValueKind::Bits("10".to_owned()), // narrow -> "0010"
                },
            ],
            children: Vec::new(),
        };

        assert!(bus.can_expand_bits());
        let bits = bus.expand_bits();
        assert_eq!(bits.len(), 4);

        // Bit 0 (LSB): 1 @ 0 (dedup at 10), 0 @ 20
        assert_eq!(bits[0].id, "ports/bus/[0]");
        assert_eq!(bits[0].name, "bus[0]");
        assert_eq!(bits[0].full_path, "top.bus[0]");
        assert_eq!(bits[0].bits, 1);
        assert!(!bits[0].is_static);
        assert_eq!(
            bits[0].transitions,
            vec![
                Transition {
                    time_ps: 0,
                    value: SignalValueKind::Bit(BitState::One)
                },
                Transition {
                    time_ps: 20,
                    value: SignalValueKind::Bit(BitState::Zero)
                },
            ]
        );

        // Bit 1: X @ 0, 0 @ 10, 1 @ 20
        assert_eq!(
            bits[1].transitions,
            vec![
                Transition {
                    time_ps: 0,
                    value: SignalValueKind::Bit(BitState::X)
                },
                Transition {
                    time_ps: 10,
                    value: SignalValueKind::Bit(BitState::Zero)
                },
                Transition {
                    time_ps: 20,
                    value: SignalValueKind::Bit(BitState::One)
                },
            ]
        );

        // Bit 2: 1 @ 0 (dedup at 10), 0 @ 20
        assert_eq!(bits[2].transitions.len(), 2);
        assert_eq!(
            bits[2].transitions[0].value,
            SignalValueKind::Bit(BitState::One)
        );
        assert_eq!(
            bits[2].transitions[1].value,
            SignalValueKind::Bit(BitState::Zero)
        );

        // Bit 3 (MSB): 0 @ 0, Z @ 10, 0 @ 20
        assert_eq!(
            bits[3].transitions,
            vec![
                Transition {
                    time_ps: 0,
                    value: SignalValueKind::Bit(BitState::Zero)
                },
                Transition {
                    time_ps: 10,
                    value: SignalValueKind::Bit(BitState::Z)
                },
                Transition {
                    time_ps: 20,
                    value: SignalValueKind::Bit(BitState::Zero)
                },
            ]
        );

        // slice_bit matches expand_bits exactly and rejects out-of-range indices.
        for (idx, expanded) in bits.iter().enumerate() {
            let sliced = bus.slice_bit(idx as u32).unwrap();
            assert_eq!(sliced.id, expanded.id);
            assert_eq!(sliced.name, expanded.name);
            assert_eq!(sliced.transitions, expanded.transitions);
        }
        assert!(bus.slice_bit(4).is_none());

        // 1-bit signals, signals with structural children, Real/Text, and >256-bit buses are not bit-expandable.
        assert!(!bits[0].can_expand_bits());
        let mut with_children = bus.clone();
        with_children.children.push(bits[0].clone());
        assert!(!with_children.can_expand_bits());

        let mut real_sig = bus.clone();
        real_sig.transitions = vec![Transition {
            time_ps: 0,
            value: SignalValueKind::Real(1.25),
        }];
        assert!(!real_sig.can_expand_bits());

        let mut huge_sig = bus.clone();
        huge_sig.bits = MAX_EXPANDABLE_BIT_CHILDREN + 1;
        assert!(!huge_sig.can_expand_bits());
    }
}
