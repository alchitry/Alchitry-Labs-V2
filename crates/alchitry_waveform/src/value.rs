use num_bigint::{BigInt, BigUint};
use serde::{Deserialize, Serialize};

use crate::packed_bits::{BitState, PackedBits};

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

/// Decoded value of a signal at a point in time.
///
/// Smart constructors ([`Self::from_u64`], [`Self::from_bit_str`], [`Self::bits`],
/// [`Self::from_packed_bits`]) enforce a canonical representation invariant:
/// - 1-bit vectors use [`Self::Bit`].
/// - `2..=64`-bit two-state (`0`/`1` only) vectors use [`Self::U64`] with upper bits masked to zero.
/// - `> 64`-bit or 4-state (`X`/`Z`) vectors (and empty 0-bit placeholders) use [`Self::Bits`].
#[derive(Clone, Debug)]
pub enum SignalValueKind {
    Bit(BitState),
    /// Compact inline two-state bit-vector (`width` in `2..=64`, upper bits zeroed).
    /// Eliminates per-transition heap allocations for `<= 64`-bit 2-state buses.
    U64 {
        value: u64,
        width: u8,
    },
    /// Compact 2-bit-per-bit (`00=0, 01=1, 10=X, 11=Z`) bit-vector for `> 64`-bit or
    /// 4-state (`X`/`Z`) buses. Stored inline with zero heap allocation for `<= 64` bits.
    Bits(PackedBits),
    Real(f64),
    Text(Box<str>),
}

// Guard the compact enum layout (down from 32 B to 24 B via PackedBitsRepr niche + Box<str>).
const _: () = assert!(std::mem::size_of::<SignalValueKind>() <= 24);

#[inline]
pub(crate) fn mask_u64_width(width: u8) -> u64 {
    if width == 0 {
        0
    } else if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    }
}

#[inline]
pub(crate) fn sign_extend_u64(value: u64, width: u8) -> i64 {
    if width == 0 || width >= 64 {
        value as i64
    } else {
        let shift = 64 - width;
        ((value << shift) as i64) >> shift
    }
}

#[inline]
pub(crate) fn parse_u64_two_state(bits: &str) -> Option<u64> {
    if bits.is_empty() || bits.len() > 64 {
        return None;
    }
    let mut acc = 0u64;
    for b in bits.bytes() {
        match b {
            b'0' => acc <<= 1,
            b'1' => acc = (acc << 1) | 1,
            _ => return None,
        }
    }
    Some(acc)
}

impl PartialEq for SignalValueKind {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bit(a), Self::Bit(b)) => a == b,
            (
                Self::U64 {
                    value: va,
                    width: wa,
                },
                Self::U64 {
                    value: vb,
                    width: wb,
                },
            ) => va == vb && wa == wb,
            (Self::Bits(a), Self::Bits(b)) => a == b,
            (Self::U64 { value, width }, Self::Bits(bits))
            | (Self::Bits(bits), Self::U64 { value, width }) => {
                bits.width() == u32::from(*width) && bits.to_u64() == Some(*value)
            }
            (Self::Real(a), Self::Real(b)) => a == b,
            (Self::Text(a), Self::Text(b)) => a == b,
            _ => false,
        }
    }
}

impl SignalValueKind {
    /// Creates the canonical [`SignalValueKind`] representation from an MSB-first bit string
    /// (`0`, `1`, `x`, `z`), preserving its exact bit width (including empty `""`).
    pub fn bits(raw: &str) -> Self {
        if raw.is_empty() {
            return Self::Bits(PackedBits::from_bit_str(raw));
        }
        Self::from_bit_str(raw, raw.len() as u32)
    }

    /// Creates the canonical [`SignalValueKind`] from a [`PackedBits`] buffer, promoting
    /// 1-bit values to [`Self::Bit`] and `2..=64`-bit two-state values to [`Self::U64`].
    #[inline]
    pub fn from_packed_bits(bits: PackedBits) -> Self {
        let width = bits.width();
        if width == 0 {
            return Self::Bits(bits);
        }
        if width == 1 {
            return Self::Bit(bits.bit_at(0));
        }
        if width <= 64
            && let Some(value) = bits.to_u64()
        {
            return Self::U64 {
                value,
                width: width as u8,
            };
        }
        Self::Bits(bits)
    }

    /// Creates the most compact representation for a two-state value of `width` bits.
    #[inline]
    pub fn from_u64(value: u64, width: u32) -> Self {
        if width <= 1 {
            Self::Bit(if (value & 1) != 0 {
                BitState::One
            } else {
                BitState::Zero
            })
        } else if width <= 64 {
            let w = width as u8;
            Self::U64 {
                value: value & mask_u64_width(w),
                width: w,
            }
        } else {
            Self::Bits(PackedBits::from_u64(value, width))
        }
    }

    /// Creates the most compact representation from a bit string normalized to `target_width`.
    pub fn from_bit_str(raw: &str, target_width: u32) -> Self {
        let width = target_width.max(1) as usize;
        if width == 1 {
            let ch = raw.bytes().last().map(|b| b as char).unwrap_or('0');
            return Self::Bit(BitState::from_char(ch));
        }
        if width <= 64 {
            let slice = if raw.len() > width {
                &raw[raw.len() - width..]
            } else {
                raw
            };
            if let Some(val) = parse_u64_two_state(slice) {
                return Self::U64 {
                    value: val,
                    width: width as u8,
                };
            }
        }
        Self::Bits(PackedBits::from_bit_str_normalized(raw, width))
    }

    /// Extracts a single bit at `bit_pos` (`0` = LSB) without heap allocations.
    #[inline]
    pub fn bit_at(&self, bit_pos: usize) -> Option<BitState> {
        match self {
            Self::Bit(b) => (bit_pos == 0).then_some(*b),
            Self::U64 { value, width } => {
                if bit_pos < usize::from(*width) {
                    Some(if ((value >> bit_pos) & 1) != 0 {
                        BitState::One
                    } else {
                        BitState::Zero
                    })
                } else {
                    Some(BitState::Zero)
                }
            }
            Self::Bits(bits) => Some(bits.bit_at(bit_pos)),
            Self::Real(_) | Self::Text(_) => None,
        }
    }

    #[inline]
    pub fn has_x(&self) -> bool {
        match self {
            Self::Bit(BitState::X) => true,
            Self::U64 { .. } => false,
            Self::Bits(bits) => bits.has_x(),
            _ => false,
        }
    }

    #[inline]
    pub fn is_all_z(&self) -> bool {
        match self {
            Self::Bit(BitState::Z) => true,
            Self::U64 { .. } => false,
            Self::Bits(bits) => bits.is_all_z(),
            _ => false,
        }
    }

    #[inline]
    pub fn has_z(&self) -> bool {
        match self {
            Self::Bit(BitState::Z) => true,
            Self::U64 { .. } => false,
            Self::Bits(bits) => bits.has_z(),
            _ => false,
        }
    }

    #[inline]
    pub fn is_two_state(&self) -> bool {
        match self {
            Self::Bit(BitState::Zero | BitState::One) | Self::U64 { .. } | Self::Real(_) => true,
            Self::Bits(bits) => bits.is_two_state(),
            _ => false,
        }
    }

    #[inline]
    pub fn to_u64(&self) -> Option<u64> {
        match self {
            Self::Bit(BitState::Zero) => Some(0),
            Self::Bit(BitState::One) => Some(1),
            Self::U64 { value, .. } => Some(*value),
            Self::Bits(bits) => bits.to_u64(),
            _ => None,
        }
    }

    #[inline]
    pub fn to_f64(&self, signed: bool) -> Option<f64> {
        match self {
            Self::Bit(BitState::Zero) => Some(0.0),
            Self::Bit(BitState::One) => Some(if signed { -1.0 } else { 1.0 }),
            Self::U64 { value, width } => {
                if signed {
                    Some(sign_extend_u64(*value, *width) as f64)
                } else {
                    Some(*value as f64)
                }
            }
            Self::Real(v) => Some(*v),
            Self::Bits(bits) => bits.to_f64(signed),
            _ => None,
        }
    }

    /// Formats this value cleanly for waveform capsules and the live value column.
    pub fn format(&self, radix: ValueRadix, signed: bool) -> String {
        match self {
            Self::Bit(bit) => bit.as_str().to_owned(),
            Self::U64 { value, width } => format_u64(*value, *width, radix, signed),
            Self::Real(value) => format!("{value:.4}"),
            Self::Text(text) => text.to_string(),
            Self::Bits(bits) => bits.format(radix, signed),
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
                Self::U64 { value, .. } => u64::try_from(target).is_ok_and(|t| t == *value),
                Self::Bits(bits) => {
                    if bits.is_empty() || !bits.is_two_state() {
                        return false;
                    }
                    if bits.width() <= 64 {
                        return bits
                            .to_u64()
                            .is_some_and(|v| u64::try_from(target).is_ok_and(|t| t == v));
                    }
                    bits.to_biguint().as_ref() == Some(target)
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
                Self::U64 { value, width } => {
                    i64::try_from(target).is_ok_and(|t| t == sign_extend_u64(*value, *width))
                }
                Self::Bits(bits) => {
                    if bits.width() <= 64 {
                        return bits.to_u64().is_some_and(|v| {
                            i64::try_from(target)
                                .is_ok_and(|t| t == sign_extend_u64(v, bits.width() as u8))
                        });
                    }
                    bits.to_signed_bigint().as_ref() == Some(target)
                }
                Self::Real(v) => target.to_string().parse::<f64>().ok() == Some(*v),
                Self::Bit(_) | Self::Text(_) => false,
            },
            ValueSearchQuery::FourState(bit) => {
                match self {
                    Self::Bit(actual) => actual == bit,
                    Self::U64 { value, .. } => match bit {
                        BitState::X | BitState::Z => false,
                        BitState::Zero => *value == 0,
                        BitState::One => *value == 1,
                    },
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
                Self::U64 { value, width } => {
                    let w = usize::from(*width).max(pattern.len());
                    if w <= 64 {
                        parse_u64_two_state(pattern).is_some_and(|p| p == *value)
                    } else {
                        let pat_bytes = pattern.as_bytes();
                        let pat_len = pat_bytes.len();
                        for lsb_i in 0..w {
                            let pat_bit = if lsb_i < pat_len {
                                BitState::from_char(pat_bytes[pat_len - 1 - lsb_i] as char)
                            } else {
                                BitState::Zero
                            };
                            let own_bit = if lsb_i < 64 && ((value >> lsb_i) & 1) != 0 {
                                BitState::One
                            } else {
                                BitState::Zero
                            };
                            if own_bit != pat_bit {
                                return false;
                            }
                        }
                        true
                    }
                }
                Self::Bits(bits) => bits.matches_bit_pattern(pattern),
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

pub(crate) fn format_u64_hex(value: u64, width: u8) -> String {
    let nibbles = usize::from(width.max(1)).div_ceil(4);
    let mut out = String::with_capacity(nibbles + 2);
    out.push_str("0x");
    for nib in (0..nibbles).rev() {
        let digit = ((value >> (nib * 4)) & 0xF) as u8;
        let ch = match digit {
            0..=9 => (b'0' + digit) as char,
            _ => (b'A' + (digit - 10)) as char,
        };
        out.push(ch);
    }
    out
}

pub(crate) fn format_u64(value: u64, width: u8, radix: ValueRadix, default_signed: bool) -> String {
    match radix {
        ValueRadix::Binary => {
            let w = usize::from(width.max(1));
            let mut out = String::with_capacity(w + 2);
            out.push_str("0b");
            for bit_i in (0..w).rev() {
                out.push(if ((value >> bit_i) & 1) != 0 {
                    '1'
                } else {
                    '0'
                });
            }
            out
        }
        ValueRadix::Hex => format_u64_hex(value, width),
        ValueRadix::UnsignedDec => value.to_string(),
        ValueRadix::SignedDec => sign_extend_u64(value, width).to_string(),
        ValueRadix::Analog => {
            if default_signed {
                sign_extend_u64(value, width).to_string()
            } else {
                value.to_string()
            }
        }
        ValueRadix::Ascii => {
            if width < 8 {
                return format_u64_hex(value, width);
            }
            let byte_count = usize::from(width).div_ceil(8);
            let mut out = String::with_capacity(byte_count + 2);
            out.push('"');
            for byte_i in (0..byte_count).rev() {
                let byte = ((value >> (byte_i * 8)) & 0xFF) as u8;
                if byte.is_ascii_graphic() || byte == b' ' {
                    out.push(byte as char);
                } else {
                    out.push('.');
                }
            }
            out.push('"');
            out
        }
        ValueRadix::Enum => {
            if width <= 4 {
                value.to_string()
            } else {
                format_u64_hex(value, width)
            }
        }
    }
}
