use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

use lucid_sv::{NameMap, SignalName};
use num_bigint::{BigInt, BigUint, Sign};
use serde::{Deserialize, Serialize};
use wellen::{
    Hierarchy, Scope, ScopeRef, Signal, SignalRef, SignalValueRef, TimescaleUnit, VarDirection,
    VarRef, VarType,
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
    #[inline]
    pub fn from_char(ch: char) -> Self {
        match ch {
            '0' | 'l' | 'L' => Self::Zero,
            '1' | 'h' | 'H' => Self::One,
            'z' | 'Z' => Self::Z,
            _ => Self::X,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zero => "0",
            Self::One => "1",
            Self::X => "X",
            Self::Z => "Z",
        }
    }

    #[inline]
    const fn as_lower_char(self) -> char {
        match self {
            Self::Zero => '0',
            Self::One => '1',
            Self::X => 'x',
            Self::Z => 'z',
        }
    }

    /// Packs this logic level into a 2-bit code (`00=0, 01=1, 10=X, 11=Z`).
    #[inline]
    const fn code(self) -> u8 {
        match self {
            Self::Zero => 0,
            Self::One => 1,
            Self::X => 2,
            Self::Z => 3,
        }
    }

    /// Unpacks a 2-bit code (`00=0, 01=1, 10=X, 11=Z`) into a [`BitState`].
    #[inline]
    const fn from_code(code: u8) -> Self {
        match code & 3 {
            0 => Self::Zero,
            1 => Self::One,
            2 => Self::X,
            _ => Self::Z,
        }
    }
}

/// Lookup table expanding a 4-bit two-state nibble (`b3 b2 b1 b0`) into a 2-bit-per-logic-bit
/// packed byte (`0b0_b3_0_b2_0_b1_0_b0`).
const EXPAND_NIBBLE_2BIT: [u8; 16] = [
    0x00, 0x01, 0x04, 0x05, 0x10, 0x11, 0x14, 0x15, 0x40, 0x41, 0x44, 0x45, 0x50, 0x51, 0x54, 0x55,
];

#[inline]
const fn packed_byte_len(width: u32) -> usize {
    (width as usize).div_ceil(4)
}

#[inline]
const fn packed_last_byte_mask(width: u32) -> u8 {
    let rem = (width & 3) as u8;
    if rem == 0 {
        0xFF
    } else {
        (1u8 << (rem * 2)) - 1
    }
}

#[inline]
fn packed_slice_is_two_state(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| (b & 0xAA) == 0)
}

#[inline]
fn packed_slice_has_x(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .any(|&b| ((b & 0xAA) & !((b & 0x55) << 1)) != 0)
}

#[inline]
fn packed_slice_has_z(bytes: &[u8]) -> bool {
    bytes.iter().any(|&b| ((b & 0xAA) & ((b & 0x55) << 1)) != 0)
}

#[inline]
fn packed_slice_is_all_z(width: u32, bytes: &[u8]) -> bool {
    if width == 0 {
        return false;
    }
    let Some((&last, init)) = bytes.split_last() else {
        return false;
    };
    init.iter().all(|&b| b == 0xFF) && last == packed_last_byte_mask(width)
}

#[inline]
fn packed_slice_to_u64(width: u32, bytes: &[u8]) -> Option<u64> {
    if width == 0 || !packed_slice_is_two_state(bytes) {
        return None;
    }
    if bytes.len() > 16 && bytes[16..].iter().any(|&b| b != 0) {
        return None;
    }
    let mut acc = 0u64;
    for (byte_i, &b) in bytes.iter().take(16).enumerate() {
        let nibble = u64::from((b & 1) | ((b >> 1) & 2) | ((b >> 2) & 4) | ((b >> 3) & 8));
        acc |= nibble << (byte_i * 4);
    }
    Some(acc)
}

#[inline]
fn write_u64_to_packed_slice(value: u64, width: u32, dst: &mut [u8]) {
    let masked = if width >= 64 {
        value
    } else {
        value & mask_u64_width(width as u8)
    };
    let active_bytes = packed_byte_len(width.min(64)).min(dst.len());
    for (byte_i, slot) in dst[..active_bytes].iter_mut().enumerate() {
        let nibble = ((masked >> (byte_i * 4)) & 0xF) as usize;
        *slot = EXPAND_NIBBLE_2BIT[nibble];
    }
    for slot in &mut dst[active_bytes..] {
        *slot = 0;
    }
    if let Some(last) = dst.last_mut() {
        *last &= packed_last_byte_mask(width);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PackedBitsRepr {
    /// Inline storage for `<= 64`-bit 4-state vectors (zero heap allocations).
    /// `width` is in `0..=64`; unused high bits in `bytes` are always zeroed.
    Inline { width: u8, bytes: [u8; 16] },
    /// Heap storage for `> 64`-bit vectors: exact `width.div_ceil(4)` bytes (2 bits/bit).
    /// Unused high bits in the final byte are always zeroed.
    Heap { width: u32, bytes: Box<[u8]> },
}

/// Compact 2-bit-per-logic-bit (`00=0, 01=1, 10=X, 11=Z`, LSB-first) vector for
/// `> 64`-bit and 4-state (`X`/`Z`) signal values.
///
/// Stores `<= 64`-bit 4-state values inline with zero heap allocations and packs
/// `> 64`-bit values at 4× higher density than ASCII bit strings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackedBits {
    repr: PackedBitsRepr,
}

impl PackedBits {
    /// Creates an empty (0-bit) packed vector.
    #[inline]
    pub const fn empty() -> Self {
        Self {
            repr: PackedBitsRepr::Inline {
                width: 0,
                bytes: [0; 16],
            },
        }
    }

    #[inline]
    fn from_inline(width: u8, mut bytes: [u8; 16]) -> Self {
        debug_assert!(width <= 64);
        let used = packed_byte_len(u32::from(width));
        if used > 0 {
            bytes[used - 1] &= packed_last_byte_mask(u32::from(width));
        }
        for slot in &mut bytes[used..] {
            *slot = 0;
        }
        Self {
            repr: PackedBitsRepr::Inline { width, bytes },
        }
    }

    #[inline]
    fn from_packed_vec(width: u32, mut data: Vec<u8>) -> Self {
        let used = packed_byte_len(width);
        data.resize(used, 0);
        if let Some(last) = data.last_mut() {
            *last &= packed_last_byte_mask(width);
        }
        if width <= 64 {
            let mut bytes = [0u8; 16];
            bytes[..used].copy_from_slice(&data);
            Self {
                repr: PackedBitsRepr::Inline {
                    width: width as u8,
                    bytes,
                },
            }
        } else {
            Self {
                repr: PackedBitsRepr::Heap {
                    width,
                    bytes: data.into_boxed_slice(),
                },
            }
        }
    }

    #[inline]
    fn from_packed_slice(width: u32, src: &[u8]) -> Self {
        let used = packed_byte_len(width);
        if width <= 64 {
            let mut bytes = [0u8; 16];
            let copy_len = used.min(src.len());
            bytes[..copy_len].copy_from_slice(&src[..copy_len]);
            Self::from_inline(width as u8, bytes)
        } else {
            let mut data = vec![0u8; used];
            let copy_len = used.min(src.len());
            data[..copy_len].copy_from_slice(&src[..copy_len]);
            if let Some(last) = data.last_mut() {
                *last &= packed_last_byte_mask(width);
            }
            Self {
                repr: PackedBitsRepr::Heap {
                    width,
                    bytes: data.into_boxed_slice(),
                },
            }
        }
    }

    /// Creates a [`PackedBits`] from a `u64` zero-extended to `width` bits.
    pub fn from_u64(value: u64, width: u32) -> Self {
        if width <= 64 {
            let mut bytes = [0u8; 16];
            write_u64_to_packed_slice(value, width, &mut bytes);
            Self::from_inline(width as u8, bytes)
        } else {
            let mut data = vec![0u8; packed_byte_len(width)];
            write_u64_to_packed_slice(value, width, &mut data);
            Self::from_packed_vec(width, data)
        }
    }

    /// Parses an MSB-first bit string (`0`, `1`, `x`, `z`) into packed 2-bit storage.
    pub fn from_bit_str(bits: &str) -> Self {
        Self::from_bit_str_normalized(bits, bits.len())
    }

    /// Parses an MSB-first bit string normalized (zero-padded or low-truncated) to `target_width` bits.
    pub fn from_bit_str_normalized(raw: &str, target_width: usize) -> Self {
        let width_u32 = u32::try_from(target_width).unwrap_or(u32::MAX);
        let target_width = width_u32 as usize;
        if target_width == 0 {
            return Self::empty();
        }
        let slice = if raw.len() > target_width {
            &raw.as_bytes()[raw.len() - target_width..]
        } else {
            raw.as_bytes()
        };
        if target_width <= 64 {
            let mut bytes = [0u8; 16];
            for (lsb_i, &ch) in slice.iter().rev().enumerate() {
                let code = BitState::from_char(ch as char).code();
                bytes[lsb_i >> 2] |= code << ((lsb_i & 3) * 2);
            }
            Self::from_inline(target_width as u8, bytes)
        } else {
            let mut data = vec![0u8; packed_byte_len(width_u32)];
            for (lsb_i, &ch) in slice.iter().rev().enumerate() {
                let code = BitState::from_char(ch as char).code();
                data[lsb_i >> 2] |= code << ((lsb_i & 3) * 2);
            }
            Self::from_packed_vec(width_u32, data)
        }
    }

    #[inline]
    pub fn width(&self) -> u32 {
        match &self.repr {
            PackedBitsRepr::Inline { width, .. } => u32::from(*width),
            PackedBitsRepr::Heap { width, .. } => *width,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.width() == 0
    }

    #[inline]
    fn as_packed_bytes(&self) -> &[u8] {
        match &self.repr {
            PackedBitsRepr::Inline { width, bytes } => &bytes[..packed_byte_len(u32::from(*width))],
            PackedBitsRepr::Heap { bytes, .. } => bytes,
        }
    }

    /// Returns heap bytes owned by this packed vector (`0` for `<= 64`-bit inline vectors).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        match &self.repr {
            PackedBitsRepr::Inline { .. } => 0,
            PackedBitsRepr::Heap { bytes, .. } => bytes.len(),
        }
    }

    /// Extracts logic bit at `bit_pos` (`0` = LSB). Bits at or above `width` read as `0`.
    #[inline]
    pub fn bit_at(&self, bit_pos: usize) -> BitState {
        if bit_pos >= self.width() as usize {
            return BitState::Zero;
        }
        let bytes = self.as_packed_bytes();
        let code = (bytes[bit_pos >> 2] >> ((bit_pos & 3) * 2)) & 3;
        BitState::from_code(code)
    }

    #[inline]
    pub fn is_two_state(&self) -> bool {
        packed_slice_is_two_state(self.as_packed_bytes())
    }

    #[inline]
    pub fn has_x(&self) -> bool {
        packed_slice_has_x(self.as_packed_bytes())
    }

    #[inline]
    pub fn has_z(&self) -> bool {
        packed_slice_has_z(self.as_packed_bytes())
    }

    #[inline]
    pub fn is_all_z(&self) -> bool {
        packed_slice_is_all_z(self.width(), self.as_packed_bytes())
    }

    #[inline]
    pub fn to_u64(&self) -> Option<u64> {
        packed_slice_to_u64(self.width(), self.as_packed_bytes())
    }

    fn to_biguint(&self) -> Option<BigUint> {
        let width = self.width();
        if width == 0 || !self.is_two_state() {
            return None;
        }
        let packed = self.as_packed_bytes();
        let mut le_bytes = Vec::with_capacity(packed.len().div_ceil(2));
        for pair in packed.chunks(2) {
            let b0 = pair[0];
            let lo = (b0 & 1) | ((b0 >> 1) & 2) | ((b0 >> 2) & 4) | ((b0 >> 3) & 8);
            let hi = if let Some(&b1) = pair.get(1) {
                (b1 & 1) | ((b1 >> 1) & 2) | ((b1 >> 2) & 4) | ((b1 >> 3) & 8)
            } else {
                0
            };
            le_bytes.push(lo | (hi << 4));
        }
        Some(BigUint::from_bytes_le(&le_bytes))
    }

    fn to_signed_bigint(&self) -> Option<BigInt> {
        let width = self.width();
        let unsigned = self.to_biguint()?;
        if self.bit_at((width - 1) as usize) == BitState::One {
            let modulus = BigInt::from(1u8) << (width as usize);
            Some(BigInt::from_biguint(Sign::Plus, unsigned) - modulus)
        } else {
            Some(BigInt::from_biguint(Sign::Plus, unsigned))
        }
    }

    #[inline]
    pub fn to_f64(&self, signed: bool) -> Option<f64> {
        let width = self.width();
        if width == 0 || !self.is_two_state() {
            return None;
        }
        if width <= 64 {
            let raw = self.to_u64()?;
            return Some(if signed {
                sign_extend_u64(raw, width as u8) as f64
            } else {
                raw as f64
            });
        }
        if signed {
            self.to_signed_bigint()?.to_string().parse::<f64>().ok()
        } else {
            self.to_biguint()?.to_string().parse::<f64>().ok()
        }
    }

    /// Formats this vector as an MSB-first lowercase bit string (`0`, `1`, `x`, `z`).
    pub fn to_bit_string(&self) -> String {
        let width = self.width() as usize;
        let mut out = String::with_capacity(width);
        for bit_i in (0..width).rev() {
            out.push(self.bit_at(bit_i).as_lower_char());
        }
        out
    }

    /// Extracts bits `[lsb .. lsb + width)` from a vector normalized to `total_bits`.
    fn slice(&self, total_bits: u32, lsb: u32, width: u32) -> SignalValueKind {
        let bit_at_norm = |offset: u32| -> BitState {
            let src = lsb.saturating_add(offset);
            if src < total_bits {
                self.bit_at(src as usize)
            } else {
                BitState::Zero
            }
        };
        if width <= 1 {
            return SignalValueKind::Bit(bit_at_norm(0));
        }
        if width <= 64 {
            let mut val = 0u64;
            let mut all_two_state = true;
            let mut bytes = [0u8; 16];
            for bit_i in 0..width {
                let bit = bit_at_norm(bit_i);
                let code = bit.code();
                bytes[(bit_i as usize) >> 2] |= code << ((bit_i & 3) * 2);
                match bit {
                    BitState::Zero => {}
                    BitState::One => val |= 1u64 << bit_i,
                    BitState::X | BitState::Z => all_two_state = false,
                }
            }
            return if all_two_state {
                SignalValueKind::U64 {
                    value: val,
                    width: width as u8,
                }
            } else {
                SignalValueKind::Bits(Self::from_inline(width as u8, bytes))
            };
        }
        let mut data = vec![0u8; packed_byte_len(width)];
        for bit_i in 0..width {
            let code = bit_at_norm(bit_i).code();
            data[(bit_i as usize) >> 2] |= code << ((bit_i & 3) * 2);
        }
        SignalValueKind::Bits(Self::from_packed_vec(width, data))
    }

    fn format_hex(&self) -> String {
        let width = self.width() as usize;
        if width == 0 {
            return String::new();
        }
        let nibble_count = width.div_ceil(4);
        let mut out = String::with_capacity(nibble_count + 2);
        out.push_str("0x");
        for nib in (0..nibble_count).rev() {
            let low = nib * 4;
            let high = (low + 4).min(width);
            let mut has_x = false;
            let mut has_z = false;
            let mut all_z = true;
            let mut val = 0u8;
            for bit_i in (low..high).rev() {
                match self.bit_at(bit_i) {
                    BitState::Zero => {
                        all_z = false;
                        val <<= 1;
                    }
                    BitState::One => {
                        all_z = false;
                        val = (val << 1) | 1;
                    }
                    BitState::X => {
                        all_z = false;
                        has_x = true;
                    }
                    BitState::Z => {
                        has_z = true;
                    }
                }
            }
            if has_x {
                out.push('X');
            } else if all_z {
                out.push('Z');
            } else if has_z {
                out.push('z');
            } else {
                let ch = match val {
                    0..=9 => (b'0' + val) as char,
                    _ => (b'A' + (val - 10)) as char,
                };
                out.push(ch);
            }
        }
        out
    }

    fn format(&self, radix: ValueRadix, default_signed: bool) -> String {
        let width = self.width();
        if width == 0 {
            return String::new();
        }
        if width <= 64
            && let Some(val) = self.to_u64()
        {
            return format_u64(val, width as u8, radix, default_signed);
        }
        let all_zero_one = self.is_two_state();
        match radix {
            ValueRadix::Binary => {
                let mut out = String::with_capacity(width as usize + 2);
                out.push_str("0b");
                for bit_i in (0..width as usize).rev() {
                    out.push(self.bit_at(bit_i).as_lower_char());
                }
                out
            }
            ValueRadix::Hex => self.format_hex(),
            ValueRadix::UnsignedDec => {
                if all_zero_one {
                    self.to_biguint()
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| self.format_hex())
                } else {
                    self.format_hex()
                }
            }
            ValueRadix::SignedDec => {
                if all_zero_one {
                    self.to_signed_bigint()
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| self.format_hex())
                } else {
                    self.format_hex()
                }
            }
            ValueRadix::Analog => {
                if all_zero_one {
                    if default_signed {
                        self.to_signed_bigint()
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| self.format_hex())
                    } else {
                        self.to_biguint()
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| self.format_hex())
                    }
                } else {
                    self.format_hex()
                }
            }
            ValueRadix::Ascii => {
                if !all_zero_one || width < 8 {
                    return self.format_hex();
                }
                let byte_count = (width as usize).div_ceil(8);
                let mut out = String::with_capacity(byte_count + 2);
                out.push('"');
                for byte_i in (0..byte_count).rev() {
                    let mut byte = 0u8;
                    for bit_off in (0..8).rev() {
                        let bit = self.bit_at(byte_i * 8 + bit_off);
                        byte = (byte << 1) | u8::from(bit == BitState::One);
                    }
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
                if all_zero_one && width <= 4 {
                    self.to_u64()
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| self.format_hex())
                } else {
                    self.format_hex()
                }
            }
        }
    }

    fn matches_bit_pattern(&self, pattern: &str) -> bool {
        let width = (self.width() as usize).max(pattern.len());
        let pat_bytes = pattern.as_bytes();
        let pat_len = pat_bytes.len();
        for lsb_i in 0..width {
            let pat_bit = if lsb_i < pat_len {
                BitState::from_char(pat_bytes[pat_len - 1 - lsb_i] as char)
            } else {
                BitState::Zero
            };
            if self.bit_at(lsb_i) != pat_bit {
                return false;
            }
        }
        true
    }
}

impl From<&str> for PackedBits {
    fn from(bits: &str) -> Self {
        Self::from_bit_str(bits)
    }
}

impl From<String> for PackedBits {
    fn from(bits: String) -> Self {
        Self::from_bit_str(&bits)
    }
}

/// Decoded value of a signal at a point in time.
#[derive(Clone, Debug)]
pub enum SignalValueKind {
    Bit(BitState),
    /// Compact inline two-state bit-vector (`width` in `1..=64`, upper bits zeroed).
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
fn mask_u64_width(width: u8) -> u64 {
    if width == 0 {
        0
    } else if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    }
}

#[inline]
fn sign_extend_u64(value: u64, width: u8) -> i64 {
    if width == 0 || width >= 64 {
        value as i64
    } else {
        let shift = 64 - width;
        ((value << shift) as i64) >> shift
    }
}

#[inline]
fn parse_u64_two_state(bits: &str) -> Option<u64> {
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
    /// Creates a [`SignalValueKind::Bits`] packed from an MSB-first bit string (`0`, `1`, `x`, `z`).
    pub fn bits(raw: &str) -> Self {
        Self::Bits(PackedBits::from_bit_str(raw))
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

/// Number of transitions stored per immutable structural-sharing block (power of 2).
pub const TRANSITION_BLOCK_SIZE: usize = 1024;
const TRANSITION_BLOCK_SHIFT: usize = 10;
const TRANSITION_BLOCK_MASK: usize = TRANSITION_BLOCK_SIZE - 1;
/// Number of transitions summarized per fine-grained subchunk within a block.
pub const TRANSITION_SUBCHUNK_SIZE: usize = 64;
const TRANSITION_SUBCHUNK_SHIFT: usize = 6;
/// Number of blocks summarized per top-level super-block (`32 * 1024 = 32,768` transitions).
const SUPER_BLOCK_STRIDE: usize = 32;

/// Precomputed exact summary over a contiguous range of transitions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransitionRangeSummary {
    pub start_time_ps: u64,
    pub end_time_ps: u64,
    pub min_unsigned: f64,
    pub max_unsigned: f64,
    pub min_signed: f64,
    pub max_signed: f64,
    /// Maximum time gap (`t[i+1].time_ps - t[i].time_ps`) between consecutive
    /// transitions inside this summarized range.
    pub max_gap_ps: u64,
    pub bits_or: u64,
    pub bits_and: u64,
    pub has_exact_u64_bits: bool,
    pub has_numeric: bool,
    pub has_x: bool,
    pub has_z: bool,
    pub has_invalid_numeric: bool,
}

impl TransitionRangeSummary {
    #[inline]
    pub fn from_transition(t: &Transition) -> Self {
        Self::from_parts(t.time_ps, &t.value)
    }

    #[inline]
    fn from_parts(time_ps: u64, value: &SignalValueKind) -> Self {
        let u = value.to_f64(false).filter(|v| v.is_finite());
        let s = value.to_f64(true).filter(|v| v.is_finite());
        let has_numeric = u.is_some() && s.is_some();
        let u64_val = value.to_u64();
        Self {
            start_time_ps: time_ps,
            end_time_ps: time_ps,
            min_unsigned: u.unwrap_or(f64::INFINITY),
            max_unsigned: u.unwrap_or(f64::NEG_INFINITY),
            min_signed: s.unwrap_or(f64::INFINITY),
            max_signed: s.unwrap_or(f64::NEG_INFINITY),
            max_gap_ps: 0,
            bits_or: u64_val.unwrap_or(0),
            bits_and: u64_val.unwrap_or(u64::MAX),
            has_exact_u64_bits: u64_val.is_some(),
            has_numeric,
            has_x: value.has_x(),
            has_z: value.has_z(),
            has_invalid_numeric: !has_numeric,
        }
    }

    #[inline]
    pub fn merge_transition(&mut self, t: &Transition) {
        self.merge_parts(t.time_ps, &t.value);
    }

    #[inline]
    fn merge_parts(&mut self, time_ps: u64, value: &SignalValueKind) {
        if time_ps >= self.end_time_ps {
            self.max_gap_ps = self.max_gap_ps.max(time_ps - self.end_time_ps);
            self.end_time_ps = time_ps;
        } else if time_ps < self.start_time_ps {
            self.start_time_ps = time_ps;
        }
        if let (Some(u), Some(s)) = (
            value.to_f64(false).filter(|v| v.is_finite()),
            value.to_f64(true).filter(|v| v.is_finite()),
        ) {
            self.min_unsigned = self.min_unsigned.min(u);
            self.max_unsigned = self.max_unsigned.max(u);
            self.min_signed = self.min_signed.min(s);
            self.max_signed = self.max_signed.max(s);
            self.has_numeric = true;
        } else {
            self.has_invalid_numeric = true;
        }
        if let Some(v) = value.to_u64() {
            self.bits_or |= v;
            self.bits_and &= v;
        } else {
            self.has_exact_u64_bits = false;
        }
        if value.has_x() {
            self.has_x = true;
        }
        if value.has_z() {
            self.has_z = true;
        }
    }

    #[inline]
    pub fn merge(&mut self, other: &Self) {
        if other.start_time_ps >= self.end_time_ps {
            self.max_gap_ps = self.max_gap_ps.max(other.start_time_ps - self.end_time_ps);
        }
        self.max_gap_ps = self.max_gap_ps.max(other.max_gap_ps);
        if other.start_time_ps < self.start_time_ps {
            self.start_time_ps = other.start_time_ps;
        }
        if other.end_time_ps > self.end_time_ps {
            self.end_time_ps = other.end_time_ps;
        }
        if other.has_numeric {
            self.min_unsigned = self.min_unsigned.min(other.min_unsigned);
            self.max_unsigned = self.max_unsigned.max(other.max_unsigned);
            self.min_signed = self.min_signed.min(other.min_signed);
            self.max_signed = self.max_signed.max(other.max_signed);
            self.has_numeric = true;
        }
        if self.has_exact_u64_bits && other.has_exact_u64_bits {
            self.bits_or |= other.bits_or;
            self.bits_and &= other.bits_and;
        } else {
            self.has_exact_u64_bits = false;
        }
        self.has_x |= other.has_x;
        self.has_z |= other.has_z;
        self.has_invalid_numeric |= other.has_invalid_numeric;
    }

    #[inline]
    pub fn numeric_range(&self, signed: bool) -> Option<(f64, f64)> {
        if !self.has_numeric {
            return None;
        }
        if signed {
            Some((self.min_signed, self.max_signed))
        } else {
            Some((self.min_unsigned, self.max_unsigned))
        }
    }

    /// Summarizes bit `bit_pos` (`0..64`) across the transition range in O(1).
    /// - `Some(Some(BitState::Zero | One))`: constant across the entire range.
    /// - `Some(None)`: toggled between 0 and 1 within the range.
    /// - `None`: range has non-2-state or `> 64`-bit values (caller should inspect transitions).
    #[inline]
    pub fn summarize_bit(&self, bit_pos: u32) -> Option<Option<BitState>> {
        if !self.has_exact_u64_bits || bit_pos >= 64 {
            return None;
        }
        let mask = 1u64 << bit_pos;
        let ever_one = (self.bits_or & mask) != 0;
        let always_one = (self.bits_and & mask) != 0;
        match (ever_one, always_one) {
            (false, _) => Some(Some(BitState::Zero)),
            (true, true) => Some(Some(BitState::One)),
            (true, false) => Some(None),
        }
    }
}

/// Compact timestamp storage for a [`TransitionBlock`].
///
/// Uses relative 32-bit picosecond deltas (`4 B/transition`) whenever a block's
/// span is monotonic and fits in `u32::MAX` ps (~4.29 ms per 1,024-transition block),
/// falling back to `u64` (`8 B/transition`) for wider sparse blocks.
#[derive(Clone, Debug)]
enum BlockTimes {
    DeltaU32 { base_time_ps: u64, deltas: Vec<u32> },
    AbsoluteU64(Vec<u64>),
}

impl BlockTimes {
    fn from_transitions(transitions: &[Transition]) -> Self {
        let len = transitions.len();
        if len == 0 {
            return Self::AbsoluteU64(Vec::new());
        }
        let base = transitions[0].time_ps;
        let mut monotonic = true;
        let mut prev = base;
        for t in &transitions[1..] {
            if t.time_ps < prev {
                monotonic = false;
                break;
            }
            prev = t.time_ps;
        }
        if monotonic && prev.saturating_sub(base) <= u64::from(u32::MAX) {
            let mut deltas = Vec::with_capacity(len);
            for t in transitions {
                deltas.push((t.time_ps - base) as u32);
            }
            Self::DeltaU32 {
                base_time_ps: base,
                deltas,
            }
        } else {
            let mut times = Vec::with_capacity(len);
            for t in transitions {
                times.push(t.time_ps);
            }
            Self::AbsoluteU64(times)
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::DeltaU32 { deltas, .. } => deltas.len(),
            Self::AbsoluteU64(times) => times.len(),
        }
    }

    #[inline]
    fn get(&self, idx: usize) -> Option<u64> {
        match self {
            Self::DeltaU32 {
                base_time_ps,
                deltas,
            } => deltas
                .get(idx)
                .map(|&d| base_time_ps.saturating_add(u64::from(d))),
            Self::AbsoluteU64(times) => times.get(idx).copied(),
        }
    }

    #[inline]
    fn partition_point_from(&self, offset: usize, time_ps: u64, inclusive: bool) -> usize {
        match self {
            Self::DeltaU32 {
                base_time_ps,
                deltas,
            } => {
                let slice = &deltas[offset..];
                if slice.is_empty() {
                    return 0;
                }
                if inclusive {
                    if time_ps < *base_time_ps {
                        return 0;
                    }
                    let rel = time_ps - *base_time_ps;
                    if rel >= u64::from(u32::MAX) {
                        return slice.len();
                    }
                    let rel_u32 = rel as u32;
                    if slice[0] > rel_u32 {
                        0
                    } else {
                        slice.partition_point(|&d| d <= rel_u32)
                    }
                } else {
                    if time_ps <= *base_time_ps {
                        return 0;
                    }
                    let rel = time_ps - *base_time_ps;
                    if rel > u64::from(u32::MAX) {
                        return slice.len();
                    }
                    let rel_u32 = rel as u32;
                    if slice[0] >= rel_u32 {
                        0
                    } else {
                        slice.partition_point(|&d| d < rel_u32)
                    }
                }
            }
            Self::AbsoluteU64(times) => {
                let slice = &times[offset..];
                if slice.is_empty() {
                    return 0;
                }
                if inclusive {
                    if slice[0] > time_ps {
                        0
                    } else {
                        slice.partition_point(|&t| t <= time_ps)
                    }
                } else if slice[0] >= time_ps {
                    0
                } else {
                    slice.partition_point(|&t| t < time_ps)
                }
            }
        }
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        match self {
            Self::DeltaU32 { deltas, .. } => deltas.len() * std::mem::size_of::<u32>(),
            Self::AbsoluteU64(times) => times.len() * std::mem::size_of::<u64>(),
        }
    }
}

/// Compact typed value column for a [`TransitionBlock`].
#[derive(Clone, Debug)]
enum BlockValues {
    /// 1-bit two-state packed (1 bit per transition: 128 B per 1,024-transition block).
    Bit2 { data: Vec<u8>, len: usize },
    /// 1-bit four-state packed (2 bits per transition: 00=0, 01=1, 10=X, 11=Z).
    Bit4 { data: Vec<u8>, len: usize },
    /// 2..=8-bit two-state values (1 B/transition).
    U8 { width: u8, data: Vec<u8> },
    /// 9..=16-bit two-state values (2 B/transition).
    U16 { width: u8, data: Vec<u16> },
    /// 17..=32-bit two-state values (4 B/transition).
    U32 { width: u8, data: Vec<u32> },
    /// 33..=64-bit two-state values (8 B/transition).
    U64 { width: u8, data: Vec<u64> },
    /// Uniform-width `> 64`-bit or 4-state (`X`/`Z`) multi-bit values packed into a single
    /// contiguous byte buffer at exact 2 bits per logic bit (`00=0, 01=1, 10=X, 11=Z`, LSB-first).
    Packed4State {
        width: u32,
        bytes_per_val: usize,
        data: Vec<u8>,
    },
    /// IEEE-754 real values (8 B/transition).
    Real(Vec<f64>),
    /// Fallback for text, empty, or mixed-width/mixed-variant blocks.
    Generic(Vec<SignalValueKind>),
}

impl BlockValues {
    fn from_transitions(transitions: Vec<Transition>) -> Self {
        let len = transitions.len();
        if len == 0 {
            return Self::Generic(Vec::new());
        }
        match &transitions[0].value {
            SignalValueKind::Bit(_) => {
                let mut all_bit = true;
                let mut all_two_state = true;
                for t in &transitions {
                    match t.value {
                        SignalValueKind::Bit(BitState::Zero | BitState::One) => {}
                        SignalValueKind::Bit(_) => all_two_state = false,
                        _ => {
                            all_bit = false;
                            break;
                        }
                    }
                }
                if all_bit && all_two_state {
                    let mut data = vec![0u8; len.div_ceil(8)];
                    for (i, t) in transitions.iter().enumerate() {
                        if matches!(t.value, SignalValueKind::Bit(BitState::One)) {
                            data[i >> 3] |= 1u8 << (i & 7);
                        }
                    }
                    return Self::Bit2 { data, len };
                }
                if all_bit {
                    let mut data = vec![0u8; len.div_ceil(4)];
                    for (i, t) in transitions.iter().enumerate() {
                        let code = match t.value {
                            SignalValueKind::Bit(b) => b.code(),
                            _ => BitState::X.code(),
                        };
                        data[i >> 2] |= code << ((i & 3) * 2);
                    }
                    return Self::Bit4 { data, len };
                }
            }
            SignalValueKind::U64 { .. } | SignalValueKind::Bits(_) => {
                let target_width = match &transitions[0].value {
                    SignalValueKind::U64 { width, .. } => u32::from(*width),
                    SignalValueKind::Bits(bits) => bits.width(),
                    _ => 0,
                };
                if target_width >= 2 {
                    let mut all_same_width = true;
                    let mut all_two_state_u64 = target_width <= 64;
                    for t in &transitions {
                        match &t.value {
                            SignalValueKind::U64 { width, .. }
                                if u32::from(*width) == target_width => {}
                            SignalValueKind::Bits(bits) if bits.width() == target_width => {
                                if all_two_state_u64 && !bits.is_two_state() {
                                    all_two_state_u64 = false;
                                }
                            }
                            _ => {
                                all_same_width = false;
                                all_two_state_u64 = false;
                                break;
                            }
                        }
                    }
                    if all_same_width && all_two_state_u64 {
                        let w = target_width as u8;
                        if w <= 8 {
                            let mut data = Vec::with_capacity(len);
                            for t in &transitions {
                                if let Some(value) = t.value.to_u64() {
                                    data.push(value as u8);
                                }
                            }
                            return Self::U8 { width: w, data };
                        } else if w <= 16 {
                            let mut data = Vec::with_capacity(len);
                            for t in &transitions {
                                if let Some(value) = t.value.to_u64() {
                                    data.push(value as u16);
                                }
                            }
                            return Self::U16 { width: w, data };
                        } else if w <= 32 {
                            let mut data = Vec::with_capacity(len);
                            for t in &transitions {
                                if let Some(value) = t.value.to_u64() {
                                    data.push(value as u32);
                                }
                            }
                            return Self::U32 { width: w, data };
                        } else {
                            let mut data = Vec::with_capacity(len);
                            for t in &transitions {
                                if let Some(value) = t.value.to_u64() {
                                    data.push(value);
                                }
                            }
                            return Self::U64 { width: w, data };
                        }
                    }
                    if all_same_width {
                        let bytes_per_val = packed_byte_len(target_width);
                        let mut data = vec![0u8; len.saturating_mul(bytes_per_val)];
                        for (i, t) in transitions.iter().enumerate() {
                            let dst = &mut data[i * bytes_per_val..(i + 1) * bytes_per_val];
                            match &t.value {
                                SignalValueKind::U64 { value, .. } => {
                                    write_u64_to_packed_slice(*value, target_width, dst);
                                }
                                SignalValueKind::Bits(bits) => {
                                    dst.copy_from_slice(bits.as_packed_bytes());
                                }
                                _ => {}
                            }
                        }
                        return Self::Packed4State {
                            width: target_width,
                            bytes_per_val,
                            data,
                        };
                    }
                }
            }
            SignalValueKind::Real(_)
                if transitions
                    .iter()
                    .all(|t| matches!(t.value, SignalValueKind::Real(_))) =>
            {
                let mut data = Vec::with_capacity(len);
                for t in &transitions {
                    if let SignalValueKind::Real(r) = t.value {
                        data.push(r);
                    }
                }
                return Self::Real(data);
            }
            _ => {}
        }

        let mut values = Vec::with_capacity(len);
        for t in transitions {
            values.push(t.value);
        }
        Self::Generic(values)
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Bit2 { len, .. } | Self::Bit4 { len, .. } => *len,
            Self::U8 { data, .. } => data.len(),
            Self::U16 { data, .. } => data.len(),
            Self::U32 { data, .. } => data.len(),
            Self::U64 { data, .. } => data.len(),
            Self::Packed4State {
                bytes_per_val,
                data,
                ..
            } => data.len() / (*bytes_per_val).max(1),
            Self::Real(data) => data.len(),
            Self::Generic(data) => data.len(),
        }
    }

    #[inline]
    fn get(&self, idx: usize) -> Option<SignalValueKind> {
        if idx >= self.len() {
            return None;
        }
        Some(match self {
            Self::Bit2 { data, .. } => {
                let is_one = ((data[idx >> 3] >> (idx & 7)) & 1) != 0;
                SignalValueKind::Bit(if is_one {
                    BitState::One
                } else {
                    BitState::Zero
                })
            }
            Self::Bit4 { data, .. } => {
                let code = (data[idx >> 2] >> ((idx & 3) * 2)) & 3;
                SignalValueKind::Bit(BitState::from_code(code))
            }
            Self::U8 { width, data } => SignalValueKind::U64 {
                value: u64::from(data[idx]),
                width: *width,
            },
            Self::U16 { width, data } => SignalValueKind::U64 {
                value: u64::from(data[idx]),
                width: *width,
            },
            Self::U32 { width, data } => SignalValueKind::U64 {
                value: u64::from(data[idx]),
                width: *width,
            },
            Self::U64 { width, data } => SignalValueKind::U64 {
                value: data[idx],
                width: *width,
            },
            Self::Packed4State {
                width,
                bytes_per_val,
                data,
            } => {
                let base = idx * bytes_per_val;
                let slice = &data[base..base + bytes_per_val];
                if *width <= 64
                    && let Some(val) = packed_slice_to_u64(*width, slice)
                {
                    SignalValueKind::U64 {
                        value: val,
                        width: *width as u8,
                    }
                } else {
                    SignalValueKind::Bits(PackedBits::from_packed_slice(*width, slice))
                }
            }
            Self::Real(data) => SignalValueKind::Real(data[idx]),
            Self::Generic(data) => data[idx].clone(),
        })
    }

    #[inline]
    fn eq_at(&self, idx: usize, other: &SignalValueKind) -> bool {
        if idx >= self.len() {
            return false;
        }
        match self {
            Self::Packed4State {
                width,
                bytes_per_val,
                data,
            } => {
                let base = idx * bytes_per_val;
                let slice = &data[base..base + bytes_per_val];
                match other {
                    SignalValueKind::U64 {
                        value,
                        width: other_width,
                    } => {
                        u32::from(*other_width) == *width
                            && packed_slice_to_u64(*width, slice) == Some(*value)
                    }
                    SignalValueKind::Bits(bits) => {
                        bits.width() == *width && bits.as_packed_bytes() == slice
                    }
                    _ => false,
                }
            }
            Self::Generic(data) => &data[idx] == other,
            _ => self.get(idx).is_some_and(|v| &v == other),
        }
    }

    #[inline]
    fn bit_at(&self, idx: usize, bit_pos: usize) -> Option<BitState> {
        if idx >= self.len() {
            return None;
        }
        match self {
            Self::Bit2 { data, .. } => (bit_pos == 0).then(|| {
                if ((data[idx >> 3] >> (idx & 7)) & 1) != 0 {
                    BitState::One
                } else {
                    BitState::Zero
                }
            }),
            Self::Bit4 { data, .. } => {
                (bit_pos == 0).then(|| BitState::from_code((data[idx >> 2] >> ((idx & 3) * 2)) & 3))
            }
            Self::U8 { width, data } => {
                if bit_pos >= usize::from(*width) {
                    return Some(BitState::Zero);
                }
                let bit = ((u64::from(data[idx]) >> bit_pos) & 1) != 0;
                Some(if bit { BitState::One } else { BitState::Zero })
            }
            Self::U16 { width, data } => {
                if bit_pos >= usize::from(*width) {
                    return Some(BitState::Zero);
                }
                let bit = ((u64::from(data[idx]) >> bit_pos) & 1) != 0;
                Some(if bit { BitState::One } else { BitState::Zero })
            }
            Self::U32 { width, data } => {
                if bit_pos >= usize::from(*width) {
                    return Some(BitState::Zero);
                }
                let bit = ((u64::from(data[idx]) >> bit_pos) & 1) != 0;
                Some(if bit { BitState::One } else { BitState::Zero })
            }
            Self::U64 { width, data } => {
                if bit_pos >= usize::from(*width) {
                    return Some(BitState::Zero);
                }
                let bit = ((data[idx] >> bit_pos) & 1) != 0;
                Some(if bit { BitState::One } else { BitState::Zero })
            }
            Self::Packed4State {
                width,
                bytes_per_val,
                data,
            } => {
                if bit_pos < *width as usize {
                    let base = idx * bytes_per_val;
                    let code = (data[base + (bit_pos >> 2)] >> ((bit_pos & 3) * 2)) & 3;
                    Some(BitState::from_code(code))
                } else {
                    Some(BitState::Zero)
                }
            }
            Self::Real(_) => None,
            Self::Generic(data) => data[idx].bit_at(bit_pos),
        }
    }

    #[inline]
    fn to_f64(&self, idx: usize, signed: bool) -> Option<f64> {
        if idx >= self.len() {
            return None;
        }
        match self {
            Self::Bit2 { data, .. } => Some(f64::from((data[idx >> 3] >> (idx & 7)) & 1)),
            Self::Bit4 { data, .. } => match (data[idx >> 2] >> ((idx & 3) * 2)) & 3 {
                0 => Some(0.0),
                1 => Some(1.0),
                _ => None,
            },
            Self::U8 { width, data } => {
                let v = u64::from(data[idx]);
                Some(if signed {
                    sign_extend_u64(v, *width) as f64
                } else {
                    v as f64
                })
            }
            Self::U16 { width, data } => {
                let v = u64::from(data[idx]);
                Some(if signed {
                    sign_extend_u64(v, *width) as f64
                } else {
                    v as f64
                })
            }
            Self::U32 { width, data } => {
                let v = u64::from(data[idx]);
                Some(if signed {
                    sign_extend_u64(v, *width) as f64
                } else {
                    v as f64
                })
            }
            Self::U64 { width, data } => {
                let v = data[idx];
                Some(if signed {
                    sign_extend_u64(v, *width) as f64
                } else {
                    v as f64
                })
            }
            Self::Packed4State {
                width,
                bytes_per_val,
                data,
            } => {
                let base = idx * bytes_per_val;
                let slice = &data[base..base + bytes_per_val];
                if !packed_slice_is_two_state(slice) {
                    return None;
                }
                if *width <= 64 {
                    let raw = packed_slice_to_u64(*width, slice)?;
                    return Some(if signed {
                        sign_extend_u64(raw, *width as u8) as f64
                    } else {
                        raw as f64
                    });
                }
                PackedBits::from_packed_slice(*width, slice).to_f64(signed)
            }
            Self::Real(data) => Some(data[idx]),
            Self::Generic(data) => data[idx].to_f64(signed),
        }
    }

    #[inline]
    fn summarize_entry(&self, time_ps: u64, idx: usize) -> TransitionRangeSummary {
        match self {
            Self::Generic(data) => TransitionRangeSummary::from_parts(time_ps, &data[idx]),
            _ => {
                let val = self.get(idx).unwrap_or(SignalValueKind::Bit(BitState::X));
                TransitionRangeSummary::from_parts(time_ps, &val)
            }
        }
    }

    #[inline]
    fn merge_entry(&self, acc: &mut TransitionRangeSummary, time_ps: u64, idx: usize) {
        match self {
            Self::Generic(data) => acc.merge_parts(time_ps, &data[idx]),
            _ => {
                let val = self.get(idx).unwrap_or(SignalValueKind::Bit(BitState::X));
                acc.merge_parts(time_ps, &val);
            }
        }
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Bit2 { data, .. }
            | Self::Bit4 { data, .. }
            | Self::U8 { data, .. }
            | Self::Packed4State { data, .. } => data.len(),
            Self::U16 { data, .. } => data.len() * std::mem::size_of::<u16>(),
            Self::U32 { data, .. } => data.len() * std::mem::size_of::<u32>(),
            Self::U64 { data, .. } => data.len() * std::mem::size_of::<u64>(),
            Self::Real(data) => data.len() * std::mem::size_of::<f64>(),
            Self::Generic(data) => {
                let base = data.len() * std::mem::size_of::<SignalValueKind>();
                let extra: usize = data
                    .iter()
                    .map(|v| match v {
                        SignalValueKind::Bits(bits) => bits.heap_bytes(),
                        SignalValueKind::Text(s) => s.len(),
                        _ => 0,
                    })
                    .sum();
                base + extra
            }
        }
    }
}

/// Immutable columnar block of up to [`TRANSITION_BLOCK_SIZE`] (1,024) transitions
/// with delta-compressed timestamps, typed value columns, and precomputed block/subchunk summaries.
#[derive(Clone, Debug)]
pub struct TransitionBlock {
    times: BlockTimes,
    values: BlockValues,
    summary: TransitionRangeSummary,
    subchunks: Vec<TransitionRangeSummary>,
}

impl TransitionBlock {
    fn from_vec(transitions: Vec<Transition>) -> Option<Self> {
        let first = transitions.first()?;
        let mut block_summary = TransitionRangeSummary::from_transition(first);
        let subchunk_count = transitions.len().div_ceil(TRANSITION_SUBCHUNK_SIZE);
        let mut subchunks = Vec::with_capacity(subchunk_count);
        for chunk in transitions.chunks(TRANSITION_SUBCHUNK_SIZE) {
            let mut sub = TransitionRangeSummary::from_transition(&chunk[0]);
            for t in &chunk[1..] {
                sub.merge_transition(t);
            }
            block_summary.merge(&sub);
            subchunks.push(sub);
        }
        let times = BlockTimes::from_transitions(&transitions);
        let values = BlockValues::from_transitions(transitions);
        Some(Self {
            times,
            values,
            summary: block_summary,
            subchunks,
        })
    }

    #[inline]
    fn len(&self) -> usize {
        self.times.len()
    }

    #[inline]
    fn time_at(&self, idx: usize) -> Option<u64> {
        self.times.get(idx)
    }

    #[inline]
    fn value_at(&self, idx: usize) -> Option<SignalValueKind> {
        self.values.get(idx)
    }

    #[inline]
    fn last_value_eq(&self, value: &SignalValueKind) -> bool {
        self.len()
            .checked_sub(1)
            .is_some_and(|i| self.values.eq_at(i, value))
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        self.times.heap_bytes()
            + self.values.heap_bytes()
            + self.subchunks.len() * std::mem::size_of::<TransitionRangeSummary>()
    }

    fn summarize_local_range(&self, start: usize, end: usize) -> Option<TransitionRangeSummary> {
        let len = self.len();
        let start = start.min(len);
        let end = end.min(len);
        if start >= end {
            return None;
        }
        if start == 0 && end == len {
            return Some(self.summary);
        }
        if end - start <= TRANSITION_SUBCHUNK_SIZE {
            let mut acc = self.values.summarize_entry(self.times.get(start)?, start);
            for i in start + 1..end {
                if let Some(t) = self.times.get(i) {
                    self.values.merge_entry(&mut acc, t, i);
                }
            }
            return Some(acc);
        }

        let mut acc: Option<TransitionRangeSummary> = None;
        let mut merge_into = |s: TransitionRangeSummary| {
            if let Some(ref mut cur) = acc {
                cur.merge(&s);
            } else {
                acc = Some(s);
            }
        };

        let first_sub = start >> TRANSITION_SUBCHUNK_SHIFT;
        let last_sub = (end - 1) >> TRANSITION_SUBCHUNK_SHIFT;
        let first_sub_end = ((first_sub + 1) << TRANSITION_SUBCHUNK_SHIFT).min(end);

        if start == (first_sub << TRANSITION_SUBCHUNK_SHIFT)
            && first_sub_end == ((first_sub + 1) << TRANSITION_SUBCHUNK_SHIFT)
        {
            merge_into(self.subchunks[first_sub]);
        } else {
            let mut partial = self.values.summarize_entry(self.times.get(start)?, start);
            for i in start + 1..first_sub_end {
                if let Some(t) = self.times.get(i) {
                    self.values.merge_entry(&mut partial, t, i);
                }
            }
            merge_into(partial);
        }

        for sub in &self.subchunks[first_sub + 1..last_sub] {
            merge_into(*sub);
        }

        if last_sub > first_sub {
            let last_sub_start = last_sub << TRANSITION_SUBCHUNK_SHIFT;
            let last_sub_full_end = ((last_sub + 1) << TRANSITION_SUBCHUNK_SHIFT).min(len);
            if end == last_sub_full_end {
                merge_into(self.subchunks[last_sub]);
            } else {
                let mut partial = self
                    .values
                    .summarize_entry(self.times.get(last_sub_start)?, last_sub_start);
                for i in last_sub_start + 1..end {
                    if let Some(t) = self.times.get(i) {
                        self.values.merge_entry(&mut partial, t, i);
                    }
                }
                merge_into(partial);
            }
        }
        acc
    }
}

/// Shared compressed `wellen` backend kept alive only while lazy signals remain unloaded.
struct LazyWaveSource {
    wave: Mutex<wellen::simple::Waveform>,
    time_table_ps: Arc<[u64]>,
}

impl LazyWaveSource {
    fn decode_one(&self, signal_ref: SignalRef, bits: u32) -> WaveTransitionsData {
        let mut wave = self.wave.lock().unwrap_or_else(|e| e.into_inner());
        wave.load_signals(&[signal_ref]);
        let decoded = wave
            .get_signal(signal_ref)
            .map(|signal| decode_wellen_signal_data(signal, bits, &self.time_table_ps))
            .unwrap_or_default();
        // Immediately release wellen's copy so we never hold duplicate decoded buffers in RAM.
        wave.unload_signals(&[signal_ref]);
        decoded
    }
}

struct LazySignalTrack {
    source: Mutex<Option<Arc<LazyWaveSource>>>,
    signal_ref: SignalRef,
    bits: u32,
    is_bit_vector: bool,
    loaded: OnceLock<WaveTransitionsData>,
}

impl LazySignalTrack {
    fn new(
        source: Arc<LazyWaveSource>,
        signal_ref: SignalRef,
        bits: u32,
        is_bit_vector: bool,
    ) -> Self {
        Self {
            source: Mutex::new(Some(source)),
            signal_ref,
            bits,
            is_bit_vector,
            loaded: OnceLock::new(),
        }
    }

    #[inline]
    fn is_loaded(&self) -> bool {
        self.loaded.get().is_some()
    }

    #[inline]
    fn data(&self) -> &WaveTransitionsData {
        self.loaded.get_or_init(|| {
            // OnceLock guarantees this initializer runs at most once on success;
            // clearing the Arc after decoding releases the shared wellen backend
            // once all lazy signals load while staying retry-safe on unwind.
            let source = self
                .source
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let decoded = source
                .map(|src| src.decode_one(self.signal_ref, self.bits))
                .unwrap_or_default();
            *self.source.lock().unwrap_or_else(|e| e.into_inner()) = None;
            decoded
        })
    }
}

impl std::fmt::Debug for LazySignalTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazySignalTrack")
            .field("bits", &self.bits)
            .field("loaded", &self.is_loaded())
            .finish()
    }
}

#[derive(Clone, Debug, Default)]
struct WaveTransitionsData {
    blocks: Arc<[Arc<TransitionBlock>]>,
    super_blocks: Arc<[TransitionRangeSummary]>,
    len: usize,
    summary: Option<TransitionRangeSummary>,
}

impl WaveTransitionsData {
    fn from_vec(transitions: Vec<Transition>) -> Self {
        if transitions.is_empty() {
            return Self::default();
        }
        if transitions.len() <= TRANSITION_BLOCK_SIZE {
            let Some(block) = TransitionBlock::from_vec(transitions) else {
                return Self::default();
            };
            let len = block.len();
            let summary = block.summary;
            return Self {
                blocks: Arc::from([Arc::new(block)]),
                super_blocks: Arc::from([]),
                len,
                summary: Some(summary),
            };
        }
        let block_count = transitions.len().div_ceil(TRANSITION_BLOCK_SIZE);
        let mut blocks = Vec::with_capacity(block_count);
        let mut iter = transitions.into_iter();
        loop {
            let chunk: Vec<Transition> = iter.by_ref().take(TRANSITION_BLOCK_SIZE).collect();
            if chunk.is_empty() {
                break;
            }
            if let Some(block) = TransitionBlock::from_vec(chunk) {
                blocks.push(Arc::new(block));
            }
        }
        Self::from_blocks(blocks)
    }

    fn from_blocks(blocks: Vec<Arc<TransitionBlock>>) -> Self {
        if blocks.is_empty() {
            return Self::default();
        }
        let mut len = 0usize;
        let mut summary = blocks[0].summary;
        for (idx, block) in blocks.iter().enumerate() {
            len += block.len();
            if idx > 0 {
                summary.merge(&block.summary);
            }
        }
        let super_blocks: Arc<[TransitionRangeSummary]> = if blocks.len() >= SUPER_BLOCK_STRIDE {
            blocks
                .chunks(SUPER_BLOCK_STRIDE)
                .map(|chunk| {
                    let mut s = chunk[0].summary;
                    for b in &chunk[1..] {
                        s.merge(&b.summary);
                    }
                    s
                })
                .collect::<Vec<_>>()
                .into()
        } else {
            Arc::from([])
        };
        Self {
            blocks: blocks.into(),
            super_blocks,
            len,
            summary: Some(summary),
        }
    }

    fn memory_bytes(&self) -> usize {
        let blocks_table = self.blocks.len() * std::mem::size_of::<Arc<TransitionBlock>>();
        let super_table = self.super_blocks.len() * std::mem::size_of::<TransitionRangeSummary>();
        let per_block: usize = self
            .blocks
            .iter()
            .map(|b| std::mem::size_of::<TransitionBlock>() + b.heap_bytes())
            .sum();
        blocks_table + super_table + per_block
    }
}

/// Zero-copy bit-range slice view (`[lsb .. lsb + width)`) over a parent [`WaveTransitions`].
///
/// Nested struct/array slices are flattened directly onto the root parent so even deeply
/// nested children have O(1) indirection and allocate zero transition memory.
struct BitSliceTrack {
    parent: WaveTransitions,
    total_bits: u32,
    lsb: u32,
    width: u32,
    cached_summary: OnceLock<Option<TransitionRangeSummary>>,
}

impl std::fmt::Debug for BitSliceTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BitSliceTrack")
            .field("total_bits", &self.total_bits)
            .field("lsb", &self.lsb)
            .field("width", &self.width)
            .finish()
    }
}

impl BitSliceTrack {
    #[inline]
    fn extract_value(&self, idx: usize) -> Option<SignalValueKind> {
        let val = self.parent.value_at_index(idx)?;
        Some(slice_signal_value(
            &val,
            self.total_bits,
            self.lsb,
            self.width,
        ))
    }

    #[inline]
    fn bit_at(&self, idx: usize, bit_pos: usize) -> Option<BitState> {
        if idx >= self.parent.len() {
            return None;
        }
        if self.width <= 1 {
            return (bit_pos == 0)
                .then(|| self.parent.bit_at(idx, self.lsb as usize))
                .flatten();
        }
        if bit_pos >= self.width as usize {
            return self
                .parent
                .bit_at(idx, self.lsb as usize)
                .map(|_| BitState::Zero);
        }
        self.parent.bit_at(idx, self.lsb as usize + bit_pos)
    }

    #[inline]
    fn to_f64_at(&self, idx: usize, signed: bool) -> Option<f64> {
        self.extract_value(idx)?.to_f64(signed)
    }

    fn summarize_range(&self, start_idx: usize, end_idx: usize) -> Option<TransitionRangeSummary> {
        self.summarize_range_impl(start_idx, end_idx, false)
    }

    fn summarize_range_impl(
        &self,
        start_idx: usize,
        end_idx: usize,
        exact_all: bool,
    ) -> Option<TransitionRangeSummary> {
        const EXACT_SCAN_LIMIT: usize = 4_096;
        let parent_len = self.parent.len();
        let start = start_idx.min(parent_len);
        let end = end_idx.min(parent_len);
        if start >= end {
            return None;
        }
        let parent_summary = self.parent.summarize_index_range(start, end)?;

        // Fast O(1) path for <= 64-bit two-state slices: shift & mask bits_or / bits_and.
        if parent_summary.has_exact_u64_bits
            && self.width <= 64
            && self.lsb.saturating_add(self.width) <= 64
        {
            let mask = mask_u64_width(self.width as u8);
            let slice_or = (parent_summary.bits_or >> self.lsb) & mask;
            let slice_and = (parent_summary.bits_and >> self.lsb) & mask;
            if slice_or == slice_and {
                // Every transition in `[start..end)` has the exact same constant slice value!
                let u = slice_or as f64;
                let s = sign_extend_u64(slice_or, self.width as u8) as f64;
                return Some(TransitionRangeSummary {
                    start_time_ps: parent_summary.start_time_ps,
                    end_time_ps: parent_summary.end_time_ps,
                    min_unsigned: u,
                    max_unsigned: u,
                    min_signed: s,
                    max_signed: s,
                    max_gap_ps: parent_summary.max_gap_ps,
                    bits_or: slice_or,
                    bits_and: slice_and,
                    has_exact_u64_bits: true,
                    has_numeric: true,
                    has_x: false,
                    has_z: false,
                    has_invalid_numeric: false,
                });
            }
            // Bits inside this slice toggled; bits_or/bits_and/has_x/has_z are exact from
            // `parent_summary`. Compute exact numeric bounds (skipping constant 1,024-entry
            // blocks in O(1)) for exact/moderate ranges, falling back to strided sampling
            // for numeric min/max only on huge zoomed-out ranges.
            let (mut min_u, mut max_u) = (f64::INFINITY, f64::NEG_INFINITY);
            let (mut min_s, mut max_s) = (f64::INFINITY, f64::NEG_INFINITY);
            let mut observe_raw = |raw: u64| {
                let u = raw as f64;
                let s = sign_extend_u64(raw, self.width as u8) as f64;
                min_u = min_u.min(u);
                max_u = max_u.max(u);
                min_s = min_s.min(s);
                max_s = max_s.max(s);
            };
            let count = end - start;
            if exact_all || count <= EXACT_SCAN_LIMIT {
                let mut cursor = start;
                while cursor < end {
                    let block_end = ((cursor / TRANSITION_BLOCK_SIZE) + 1) * TRANSITION_BLOCK_SIZE;
                    let chunk_end = block_end.min(end);
                    if chunk_end - cursor >= 64
                        && let Some(cs) = self.parent.summarize_index_range(cursor, chunk_end)
                        && cs.has_exact_u64_bits
                    {
                        let c_or = (cs.bits_or >> self.lsb) & mask;
                        let c_and = (cs.bits_and >> self.lsb) & mask;
                        if c_or == c_and {
                            observe_raw(c_or);
                            cursor = chunk_end;
                            continue;
                        }
                    }
                    for i in cursor..chunk_end {
                        if let Some(val) = self.extract_value(i)
                            && let Some(raw) = val.to_u64()
                        {
                            observe_raw(raw);
                        }
                    }
                    cursor = chunk_end;
                }
            } else {
                let step = (count / 256).max(1);
                let mut i = start;
                while i < end {
                    if let Some(val) = self.extract_value(i)
                        && let Some(raw) = val.to_u64()
                    {
                        observe_raw(raw);
                    }
                    i += step;
                }
                if let Some(val) = self.extract_value(end - 1)
                    && let Some(raw) = val.to_u64()
                {
                    observe_raw(raw);
                }
            }
            return Some(TransitionRangeSummary {
                start_time_ps: parent_summary.start_time_ps,
                end_time_ps: parent_summary.end_time_ps,
                min_unsigned: min_u,
                max_unsigned: max_u,
                min_signed: min_s,
                max_signed: max_s,
                max_gap_ps: parent_summary.max_gap_ps,
                bits_or: slice_or,
                bits_and: slice_and,
                has_exact_u64_bits: true,
                has_numeric: min_u.is_finite(),
                has_x: false,
                has_z: false,
                has_invalid_numeric: false,
            });
        }

        // General path for wide (>64-bit) or 4-state parent ranges.
        let first_val = self.extract_value(start)?;
        let first_time = self.parent.time_at(start)?;
        let mut acc = TransitionRangeSummary::from_parts(first_time, &first_val);
        let count = end - start;
        if exact_all || count <= EXACT_SCAN_LIMIT {
            for i in (start + 1)..end {
                if let (Some(t), Some(v)) = (self.parent.time_at(i), self.extract_value(i)) {
                    acc.merge_parts(t, &v);
                }
            }
        } else {
            // Bounded sampling for huge ranges: never claim exact bit summaries or
            // absence of X/Z/invalid states from strided samples.
            let step = (count / 256).max(1);
            let mut i = start + step;
            while i < end {
                if let (Some(t), Some(v)) = (self.parent.time_at(i), self.extract_value(i)) {
                    acc.merge_parts(t, &v);
                }
                i += step;
            }
            if end - 1 > start
                && let (Some(t), Some(v)) =
                    (self.parent.time_at(end - 1), self.extract_value(end - 1))
            {
                acc.merge_parts(t, &v);
            }
            acc.has_exact_u64_bits = false;
            acc.has_x |= parent_summary.has_x;
            acc.has_z |= parent_summary.has_z;
            acc.has_invalid_numeric |= parent_summary.has_invalid_numeric;
        }
        acc.start_time_ps = parent_summary.start_time_ps;
        acc.end_time_ps = parent_summary.end_time_ps;
        acc.max_gap_ps = parent_summary.max_gap_ps;
        Some(acc)
    }

    fn global_summary(&self) -> Option<TransitionRangeSummary> {
        *self
            .cached_summary
            .get_or_init(|| self.summarize_range_impl(0, self.parent.len(), true))
    }

    fn is_static(&self) -> bool {
        let len = self.parent.len();
        if len <= 1 {
            return true;
        }
        // O(1) exact check when parent is <=64-bit two-state covering this slice.
        if let Some(parent_summary) = self.parent.global_summary()
            && parent_summary.has_exact_u64_bits
            && self.width <= 64
            && self.lsb.saturating_add(self.width) <= 64
        {
            let mask = mask_u64_width(self.width as u8);
            let slice_or = (parent_summary.bits_or >> self.lsb) & mask;
            let slice_and = (parent_summary.bits_and >> self.lsb) & mask;
            return slice_or == slice_and;
        }
        let Some(first) = self.extract_value(0) else {
            return true;
        };
        for i in 1..len {
            if self.extract_value(i).as_ref() != Some(&first) {
                return false;
            }
        }
        true
    }
}

#[inline]
fn slice_signal_value(
    value: &SignalValueKind,
    total_bits: u32,
    lsb: u32,
    width: u32,
) -> SignalValueKind {
    match value {
        SignalValueKind::U64 { value, .. } => {
            let shifted = if lsb >= 64 { 0 } else { value >> lsb };
            SignalValueKind::from_u64(shifted, width)
        }
        SignalValueKind::Bits(bits) => bits.slice(total_bits, lsb, width),
        SignalValueKind::Bit(bit) if width == 1 => {
            SignalValueKind::Bit(if lsb == 0 { *bit } else { BitState::Zero })
        }
        _ => SignalValueKind::Bit(BitState::X),
    }
}

#[derive(Clone, Debug)]
enum WaveTransitionsStorage {
    Loaded(WaveTransitionsData),
    Lazy(Arc<LazySignalTrack>),
    BitSlice(Arc<BitSliceTrack>),
}

impl Default for WaveTransitionsStorage {
    fn default() -> Self {
        Self::Loaded(WaveTransitionsData::default())
    }
}

/// Weak identity handle to a [`WaveTransitions`] block list for ABA-safe render caches.
pub type WaveTransitionsWeak = std::sync::Weak<[Arc<TransitionBlock>]>;

/// O(1)-clonable, columnar block-chunked transition series with hierarchical LOD summaries,
/// optional lazy on-demand decoding from `wellen` FST/VCD files, and zero-copy bit-range slices.
///
/// Stores timestamps and values in separate typed columns (`DeltaU32`/`AbsoluteU64` ×
/// `Bit2`/`Bit4`/`U8`/`U16`/`U32`/`U64`/`Real`/`Generic`), providing 4×–10× lower RAM usage
/// alongside O(1) random access, L1-cache-hot O(log N) timestamp lookup, O(1) global
/// signed/unsigned numeric range, and O(1) structural sharing during live streaming.
#[derive(Clone, Debug, Default)]
pub struct WaveTransitions {
    storage: WaveTransitionsStorage,
}

impl WaveTransitions {
    pub fn new() -> Self {
        Self::default()
    }

    fn from_data(data: WaveTransitionsData) -> Self {
        Self {
            storage: WaveTransitionsStorage::Loaded(data),
        }
    }

    fn lazy(
        source: Arc<LazyWaveSource>,
        signal_ref: SignalRef,
        bits: u32,
        is_bit_vector: bool,
    ) -> Self {
        Self {
            storage: WaveTransitionsStorage::Lazy(Arc::new(LazySignalTrack::new(
                source,
                signal_ref,
                bits,
                is_bit_vector,
            ))),
        }
    }

    /// Creates a zero-copy bit-range slice view (`[lsb .. lsb + width)`) sharing this
    /// transition series without copying or duplicating transition blocks.
    pub fn slice_bits(&self, total_bits: u32, lsb: u32, width: u32) -> Self {
        if width == 0 || lsb.checked_add(width).is_none_or(|end| end > total_bits) {
            return Self::default();
        }
        // Flatten nested struct/array slices directly onto the root parent for O(1) indirection.
        let (root_parent, root_total_bits, root_lsb) = match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => (
                slice.parent.clone(),
                slice.total_bits,
                slice.lsb.saturating_add(lsb),
            ),
            _ => (self.clone(), total_bits, lsb),
        };
        if root_lsb
            .checked_add(width)
            .is_none_or(|end| end > root_total_bits)
        {
            return Self::default();
        }
        Self {
            storage: WaveTransitionsStorage::BitSlice(Arc::new(BitSliceTrack {
                parent: root_parent,
                total_bits: root_total_bits,
                lsb: root_lsb,
                width,
                cached_summary: OnceLock::new(),
            })),
        }
    }

    #[inline]
    fn root_data(&self) -> &WaveTransitionsData {
        match &self.storage {
            WaveTransitionsStorage::Loaded(data) => data,
            WaveTransitionsStorage::Lazy(track) => track.data(),
            WaveTransitionsStorage::BitSlice(slice) => slice.parent.root_data(),
        }
    }

    pub fn from_vec(transitions: Vec<Transition>) -> Self {
        Self::from_data(WaveTransitionsData::from_vec(transitions))
    }

    fn from_blocks(blocks: Vec<Arc<TransitionBlock>>) -> Self {
        Self::from_data(WaveTransitionsData::from_blocks(blocks))
    }

    /// Returns `true` if this series is a zero-copy bit-range slice over a parent signal.
    #[inline]
    pub fn is_slice(&self) -> bool {
        matches!(self.storage, WaveTransitionsStorage::BitSlice(_))
    }

    /// Returns `true` if this series is backed by a lazy waveform reader (whether or not
    /// it has been materialized yet).
    #[inline]
    pub fn is_lazy(&self) -> bool {
        match &self.storage {
            WaveTransitionsStorage::Lazy(_) => true,
            WaveTransitionsStorage::BitSlice(slice) => slice.parent.is_lazy(),
            WaveTransitionsStorage::Loaded(_) => false,
        }
    }

    /// Returns `true` if transitions are currently materialized in memory (does not trigger loading).
    #[inline]
    pub fn is_loaded(&self) -> bool {
        match &self.storage {
            WaveTransitionsStorage::Loaded(_) => true,
            WaveTransitionsStorage::Lazy(track) => track.is_loaded(),
            WaveTransitionsStorage::BitSlice(slice) => slice.parent.is_loaded(),
        }
    }

    /// If backed by an unloaded lazy track, returns whether its variable type is known to be
    /// a non-bit-vector (`Real`/`String`) without triggering signal decoding.
    #[inline]
    fn is_non_bit_vector_without_loading(&self) -> Option<bool> {
        match &self.storage {
            WaveTransitionsStorage::Lazy(track) if !track.is_loaded() => Some(!track.is_bit_vector),
            WaveTransitionsStorage::BitSlice(slice) => {
                slice.parent.is_non_bit_vector_without_loading()
            }
            _ => None,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.root_data().len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.root_data().len == 0
    }

    /// Total heap memory in bytes owned directly by this transition series' blocks and
    /// summaries. Returns `0` for unloaded lazy signals and zero-copy bit-range slices.
    pub fn memory_bytes(&self) -> usize {
        match &self.storage {
            WaveTransitionsStorage::Loaded(data) => data.memory_bytes(),
            WaveTransitionsStorage::Lazy(track) => track
                .loaded
                .get()
                .map_or(0, WaveTransitionsData::memory_bytes),
            WaveTransitionsStorage::BitSlice(_) => 0,
        }
    }

    /// Stable pointer identity of the underlying immutable block list for render caches.
    #[inline]
    pub fn identity_ptr(&self) -> usize {
        let base = Arc::as_ptr(&self.root_data().blocks) as *const () as usize;
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => {
                let tag = ((slice.lsb as usize) << 16) ^ (slice.width as usize);
                base.rotate_left(7) ^ tag.wrapping_mul(0x9E37_79B9)
            }
            _ => base,
        }
    }

    /// Weak handle to the underlying block list for ABA-safe cache validation.
    #[inline]
    pub fn downgrade(&self) -> std::sync::Weak<[Arc<TransitionBlock>]> {
        Arc::downgrade(&self.root_data().blocks)
    }

    #[inline]
    pub fn matches_weak(&self, weak: &std::sync::Weak<[Arc<TransitionBlock>]>) -> bool {
        weak.upgrade()
            .is_some_and(|cached| Arc::ptr_eq(&cached, &self.root_data().blocks))
    }

    #[inline]
    pub fn global_summary(&self) -> Option<TransitionRangeSummary> {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.global_summary(),
            _ => self.root_data().summary,
        }
    }

    /// Returns the timestamp at `idx` in O(1) without decoding the value column.
    #[inline]
    pub fn time_at(&self, idx: usize) -> Option<u64> {
        let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
        let local_idx = idx & TRANSITION_BLOCK_MASK;
        self.root_data().blocks.get(block_idx)?.time_at(local_idx)
    }

    /// Returns the value at `idx` in O(1) without allocating for compact/numeric types.
    #[inline]
    pub fn value_at_index(&self, idx: usize) -> Option<SignalValueKind> {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.extract_value(idx),
            _ => {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let local_idx = idx & TRANSITION_BLOCK_MASK;
                self.root_data().blocks.get(block_idx)?.value_at(local_idx)
            }
        }
    }

    /// Extracts bit `bit_pos` (LSB = 0) at `idx` directly from the typed value column.
    #[inline]
    pub fn bit_at(&self, idx: usize, bit_pos: usize) -> Option<BitState> {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.bit_at(idx, bit_pos),
            _ => {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let local_idx = idx & TRANSITION_BLOCK_MASK;
                self.root_data()
                    .blocks
                    .get(block_idx)?
                    .values
                    .bit_at(local_idx, bit_pos)
            }
        }
    }

    /// Reads the numeric `f64` value at `idx` directly from the typed value column.
    #[inline]
    pub fn to_f64_at(&self, idx: usize, signed: bool) -> Option<f64> {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.to_f64_at(idx, signed),
            _ => {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let local_idx = idx & TRANSITION_BLOCK_MASK;
                self.root_data()
                    .blocks
                    .get(block_idx)?
                    .values
                    .to_f64(local_idx, signed)
            }
        }
    }

    #[inline]
    pub fn get(&self, idx: usize) -> Option<Transition> {
        let time_ps = self.time_at(idx)?;
        let value = self.value_at_index(idx)?;
        Some(Transition { time_ps, value })
    }

    #[inline]
    pub fn first(&self) -> Option<Transition> {
        self.get(0)
    }

    #[inline]
    pub fn last(&self) -> Option<Transition> {
        self.len().checked_sub(1).and_then(|i| self.get(i))
    }

    /// Returns the first index `i` where `time_at(i) > time_ps` (matching
    /// `slice.partition_point(|t| t.time_ps <= time_ps)`).
    #[inline]
    pub fn partition_point_time_le(&self, time_ps: u64) -> usize {
        self.partition_point_time_from(0, time_ps, true)
    }

    /// Returns the first index `i` where `time_at(i) >= time_ps` (matching
    /// `slice.partition_point(|t| t.time_ps < time_ps)`).
    #[inline]
    pub fn partition_point_time_lt(&self, time_ps: u64) -> usize {
        self.partition_point_time_from(0, time_ps, false)
    }

    /// Same as [`Self::partition_point_time_le`] (`inclusive == true`) or
    /// [`Self::partition_point_time_lt`] (`inclusive == false`), starting at `start_idx`.
    pub fn partition_point_time_from(
        &self,
        start_idx: usize,
        time_ps: u64,
        inclusive: bool,
    ) -> usize {
        let data = self.root_data();
        if start_idx >= data.len {
            return data.len;
        }
        let start_block = start_idx >> TRANSITION_BLOCK_SHIFT;
        let start_local = start_idx & TRANSITION_BLOCK_MASK;

        // Fast path for sequential column/bucket scans: check the current block
        // and immediate next block before binary-searching all remaining blocks.
        let block_idx = {
            let b0 = &data.blocks[start_block];
            let past_b0 = if inclusive {
                b0.summary.end_time_ps <= time_ps
            } else {
                b0.summary.end_time_ps < time_ps
            };
            if !past_b0 {
                start_block
            } else if start_block + 1 < data.blocks.len() {
                let b1 = &data.blocks[start_block + 1];
                let past_b1 = if inclusive {
                    b1.summary.end_time_ps <= time_ps
                } else {
                    b1.summary.end_time_ps < time_ps
                };
                if !past_b1 {
                    start_block + 1
                } else {
                    let rest = &data.blocks[start_block + 2..];
                    let rel = if inclusive {
                        rest.partition_point(|b| b.summary.end_time_ps <= time_ps)
                    } else {
                        rest.partition_point(|b| b.summary.end_time_ps < time_ps)
                    };
                    start_block + 2 + rel
                }
            } else {
                data.blocks.len()
            }
        };
        if block_idx >= data.blocks.len() {
            return data.len;
        }
        let block = &data.blocks[block_idx];
        let local_offset = if block_idx == start_block {
            start_local
        } else {
            0
        };
        let local_rel = block
            .times
            .partition_point_from(local_offset, time_ps, inclusive);
        (block_idx << TRANSITION_BLOCK_SHIFT) + local_offset + local_rel
    }

    /// Advances `idx` from `start_idx` (staying `< end_idx`) across contiguous dense
    /// regions where every transition's duration `t[i+1] - t[i] < max_gap_ps`,
    /// leaping across 32,768-transition super-blocks, 1,024-transition blocks, and
    /// 64-transition subchunks in O(log N) / O(1) time.
    pub fn advance_dense_index(&self, start_idx: usize, end_idx: usize, max_gap_ps: u64) -> usize {
        let data = self.root_data();
        let end_idx = end_idx.min(data.len);
        if max_gap_ps == 0 || start_idx + 1 >= end_idx {
            return start_idx.min(end_idx);
        }
        let mut idx = start_idx;
        let sb_size = SUPER_BLOCK_STRIDE * TRANSITION_BLOCK_SIZE;
        let sb_mask = sb_size - 1;
        let sub_mask = TRANSITION_SUBCHUNK_SIZE - 1;

        while idx + 1 < end_idx {
            // 1. Try skipping an entire 32,768-transition super-block.
            if (idx & sb_mask) == 0 && idx + sb_size < end_idx {
                let sb_idx = (idx >> TRANSITION_BLOCK_SHIFT) / SUPER_BLOCK_STRIDE;
                if let Some(sb) = data.super_blocks.get(sb_idx)
                    && sb.max_gap_ps < max_gap_ps
                    && let Some(next_time) = self.time_at(idx + sb_size)
                    && next_time.saturating_sub(sb.end_time_ps) < max_gap_ps
                {
                    idx += sb_size;
                    continue;
                }
            }

            // 2. Try skipping an entire 1,024-transition block.
            if (idx & TRANSITION_BLOCK_MASK) == 0 && idx + TRANSITION_BLOCK_SIZE < end_idx {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let block = &data.blocks[block_idx];
                if block.summary.max_gap_ps < max_gap_ps
                    && let Some(next_time) = self.time_at(idx + TRANSITION_BLOCK_SIZE)
                    && next_time.saturating_sub(block.summary.end_time_ps) < max_gap_ps
                {
                    idx += TRANSITION_BLOCK_SIZE;
                    continue;
                }
            }

            // 3. Try skipping a 64-transition subchunk.
            if (idx & sub_mask) == 0 && idx + TRANSITION_SUBCHUNK_SIZE < end_idx {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let sub_idx = (idx & TRANSITION_BLOCK_MASK) / TRANSITION_SUBCHUNK_SIZE;
                let block = &data.blocks[block_idx];
                if let Some(sub) = block.subchunks.get(sub_idx)
                    && sub.max_gap_ps < max_gap_ps
                    && let Some(next_time) = self.time_at(idx + TRANSITION_SUBCHUNK_SIZE)
                    && next_time.saturating_sub(sub.end_time_ps) < max_gap_ps
                {
                    idx += TRANSITION_SUBCHUNK_SIZE;
                    continue;
                }
            }

            // 4. Step one transition at a time until we either hit a wide transition
            //    or reach the next aligned subchunk boundary.
            let Some(cur_time) = self.time_at(idx) else {
                break;
            };
            let Some(next_time) = self.time_at(idx + 1) else {
                break;
            };
            if next_time.saturating_sub(cur_time) >= max_gap_ps {
                break;
            }
            idx += 1;
        }
        idx
    }

    /// Computes an exact [`TransitionRangeSummary`] for `[start_idx..end_idx)` in
    /// bounded O(1)/O(log N) time using precomputed subchunk, block, and super-block summaries.
    pub fn summarize_index_range(
        &self,
        start_idx: usize,
        end_idx: usize,
    ) -> Option<TransitionRangeSummary> {
        if let WaveTransitionsStorage::BitSlice(slice) = &self.storage {
            return slice.summarize_range(start_idx, end_idx);
        }
        let data = self.root_data();
        let start = start_idx.min(data.len);
        let end = end_idx.min(data.len);
        if start >= end {
            return None;
        }
        if start == 0 && end == data.len {
            return data.summary;
        }
        let first_block = start >> TRANSITION_BLOCK_SHIFT;
        let last_block = (end - 1) >> TRANSITION_BLOCK_SHIFT;
        if first_block == last_block {
            let local_start = start & TRANSITION_BLOCK_MASK;
            let local_end = end - (first_block << TRANSITION_BLOCK_SHIFT);
            return data.blocks[first_block].summarize_local_range(local_start, local_end);
        }

        let mut acc: Option<TransitionRangeSummary> = None;
        let mut merge_opt = |opt: Option<TransitionRangeSummary>| {
            if let Some(s) = opt {
                if let Some(ref mut cur) = acc {
                    cur.merge(&s);
                } else {
                    acc = Some(s);
                }
            }
        };

        // Partial leading block
        let first_local = start & TRANSITION_BLOCK_MASK;
        merge_opt(
            data.blocks[first_block]
                .summarize_local_range(first_local, data.blocks[first_block].len()),
        );

        // Full middle blocks (using super-blocks when spanning >= 32 blocks)
        let mut b = first_block + 1;
        let mid_end = last_block;
        if !data.super_blocks.is_empty() && mid_end > b {
            while b < mid_end && !b.is_multiple_of(SUPER_BLOCK_STRIDE) {
                merge_opt(Some(data.blocks[b].summary));
                b += 1;
            }
            while b + SUPER_BLOCK_STRIDE <= mid_end {
                merge_opt(Some(data.super_blocks[b / SUPER_BLOCK_STRIDE]));
                b += SUPER_BLOCK_STRIDE;
            }
        }
        while b < mid_end {
            merge_opt(Some(data.blocks[b].summary));
            b += 1;
        }

        // Partial trailing block
        let last_local_end = end - (last_block << TRANSITION_BLOCK_SHIFT);
        merge_opt(data.blocks[last_block].summarize_local_range(0, last_local_end));
        acc
    }

    /// Returns `true` if this series has 0 or 1 distinct values (handling zero-copy slices in O(1)).
    pub fn is_static_series(&self) -> bool {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.is_static(),
            _ => self.len() <= 1,
        }
    }

    #[inline]
    pub fn iter(&self) -> WaveTransitionsIter<'_> {
        self.iter_range(0..self.len())
    }

    #[inline]
    pub fn iter_range(&self, range: std::ops::Range<usize>) -> WaveTransitionsIter<'_> {
        let len = self.len();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);
        let dedup_slice = self.is_slice();
        let prev_front_val = if dedup_slice && start > 0 {
            self.value_at_index(start - 1)
        } else {
            None
        };
        WaveTransitionsIter {
            series: self,
            front: start,
            back: end,
            dedup_slice,
            prev_front_val,
        }
    }
}

pub struct WaveTransitionsIter<'a> {
    series: &'a WaveTransitions,
    front: usize,
    back: usize,
    dedup_slice: bool,
    prev_front_val: Option<SignalValueKind>,
}

impl Iterator for WaveTransitionsIter<'_> {
    type Item = Transition;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        while self.front < self.back {
            let item = self.series.get(self.front)?;
            self.front += 1;
            if self.dedup_slice {
                if self.prev_front_val.as_ref() == Some(&item.value) {
                    continue;
                }
                self.prev_front_val = Some(item.value.clone());
            }
            return Some(item);
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.back.saturating_sub(self.front);
        if self.dedup_slice {
            (0, Some(rem))
        } else {
            (rem, Some(rem))
        }
    }
}

impl DoubleEndedIterator for WaveTransitionsIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        while self.front < self.back {
            self.back -= 1;
            let idx = self.back;
            let item = self.series.get(idx)?;
            if self.dedup_slice
                && idx > 0
                && self.series.value_at_index(idx - 1).as_ref() == Some(&item.value)
            {
                continue;
            }
            return Some(item);
        }
        None
    }
}

impl<'a> IntoIterator for &'a WaveTransitions {
    type Item = Transition;
    type IntoIter = WaveTransitionsIter<'a>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl From<Vec<Transition>> for WaveTransitions {
    fn from(transitions: Vec<Transition>) -> Self {
        Self::from_vec(transitions)
    }
}

impl PartialEq for WaveTransitions {
    fn eq(&self, other: &Self) -> bool {
        if !self.is_slice() && !other.is_slice() {
            let a = self.root_data();
            let b = other.root_data();
            if a.len != b.len {
                return false;
            }
            if Arc::ptr_eq(&a.blocks, &b.blocks) {
                return true;
            }
        }
        self.iter().eq(other.iter())
    }
}

impl PartialEq<Vec<Transition>> for WaveTransitions {
    fn eq(&self, other: &Vec<Transition>) -> bool {
        if !self.is_slice() && self.len() != other.len() {
            return false;
        }
        self.iter().eq(other.iter().cloned())
    }
}

impl PartialEq<[Transition]> for WaveTransitions {
    fn eq(&self, other: &[Transition]) -> bool {
        if !self.is_slice() && self.len() != other.len() {
            return false;
        }
        self.iter().eq(other.iter().cloned())
    }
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
///
/// Only the initially expanded root signals are decoded up front (and immediately unloaded from
/// `wellen`); collapsed internal signals and submodules are decoded lazily on first access.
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
    let time_table_ps: Arc<[u64]> = wave
        .time_table()
        .iter()
        .map(|&t| convert_to_ps(t, timescale))
        .collect::<Vec<_>>()
        .into();
    let table_end_ps = time_table_ps.last().copied().unwrap_or(0);
    let duration_ps = table_end_ps.max(options.sim_time_ps_hint).max(1);

    let root_scope = select_root_scope(wave.hierarchy(), options.target_module)
        .ok_or_else(|| "waveform contains no signal scopes".to_owned())?;

    let name_lookup = options.name_map.map(build_name_lookup);

    // Only eagerly batch-load the root default-expanded signals; collapsed internal/submodule
    // signals stay unloaded in wellen's compressed store until expanded or queried.
    let eager_refs =
        collect_eager_root_signal_refs(wave.hierarchy(), root_scope, options, name_lookup.as_ref());
    if !eager_refs.is_empty() {
        wave.load_signals_multi_threaded(&eager_refs);
    }

    let source = Arc::new(LazyWaveSource {
        wave: Mutex::new(wave),
        time_table_ps: Arc::clone(&time_table_ps),
    });

    let mut groups = {
        let mut wave_guard = source.wave.lock().unwrap_or_else(|e| e.into_inner());
        let built = build_root_groups(
            &wave_guard,
            &source,
            root_scope,
            &time_table_ps,
            options,
            name_lookup.as_ref(),
        );
        // Release wellen's copies of eagerly decoded signals immediately so RAM is never doubled.
        if !eager_refs.is_empty() {
            wave_guard.unload_signals(&eager_refs);
        }
        built
    };

    if find_primary_clock(&groups).is_none() {
        promote_fallback_clock(&mut groups);
    }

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

fn collect_eager_root_signal_refs(
    hierarchy: &Hierarchy,
    root_scope_ref: ScopeRef,
    options: &WaveformLoadOptions<'_>,
    name_lookup: Option<&DesignNameLookup<'_>>,
) -> Vec<SignalRef> {
    let root_scope = &hierarchy[root_scope_ref];
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push_var = |var_ref: VarRef| {
        let sig_ref = hierarchy[var_ref].signal_ref();
        if seen.insert(sig_ref) {
            out.push(sig_ref);
        }
    };

    if options.style == ScopeStyle::Dut && !options.ports.is_empty() {
        let mut var_by_name: HashMap<&str, VarRef> = HashMap::new();
        for var_ref in root_scope.vars(hierarchy) {
            let name = hierarchy[var_ref].name(hierarchy);
            if !is_internal_simulator_var(name) {
                var_by_name.entry(name).or_insert(var_ref);
            }
        }
        for port in options.ports {
            if let Some(&var_ref) = var_by_name
                .get(port.sv_name.as_str())
                .or_else(|| var_by_name.get(port.lucid_name.as_str()))
            {
                push_var(var_ref);
            }
        }
        return out;
    }

    // Testbench / Flat mode: root scope signals are expanded by default.
    let module_lookup = name_lookup.and_then(|lookup| lookup.for_scope(hierarchy, root_scope));
    for var_ref in root_scope.vars(hierarchy) {
        let name = hierarchy[var_ref].name(hierarchy);
        if is_internal_simulator_var(name) {
            continue;
        }
        push_var(var_ref);
    }
    if let Some(lookup) = module_lookup
        && lookup.is_hls
    {
        for child_ref in root_scope.scopes(hierarchy) {
            let child = &hierarchy[child_ref];
            let is_core = child.name(hierarchy) == "u_core"
                || child
                    .component(hierarchy)
                    .is_some_and(|c| c.ends_with("__core"));
            if !is_core {
                continue;
            }
            for var_ref in child.vars(hierarchy) {
                let sv_name = hierarchy[var_ref].name(hierarchy);
                if lookup
                    .by_sv_name
                    .get(sv_name)
                    .is_some_and(|mapped| mapped.kind == "Var")
                {
                    push_var(var_ref);
                }
            }
        }
    }
    out
}

#[inline]
fn var_type_is_bit_vector(var_type: VarType) -> bool {
    !matches!(
        var_type,
        VarType::Real
            | VarType::RealTime
            | VarType::RealParameter
            | VarType::ShortReal
            | VarType::String
    )
}

#[inline]
fn looks_like_clock_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "clk" || lower == "clock" || lower.ends_with("_clk") || lower.starts_with("clk_")
}

fn promote_fallback_clock(groups: &mut [WaveGroup]) -> bool {
    for group in groups.iter_mut() {
        for sig in &mut group.signals {
            if sig.bits == 1
                && looks_like_clock_name(&sig.name)
                && is_clock_signal(&sig.name, &sig.transitions)
            {
                sig.is_clock = true;
                sig.role = SignalRole::Clock;
                return true;
            }
        }
    }
    for group in groups.iter_mut() {
        if promote_fallback_clock(&mut group.subgroups) {
            return true;
        }
    }
    false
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
    lazy_source: &Arc<LazyWaveSource>,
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
            Some(lazy_source),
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
                Some(lazy_source),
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
            None,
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
                None,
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

    // Submodules under root scope (collapsed by default -> decoded lazily on first access).
    let parent_is_hls = module_lookup.is_some_and(|l| l.is_hls);
    let mut submodules = Vec::new();
    for child_scope_ref in root_scope.scopes(hierarchy) {
        if should_skip_hls_child_scope(hierarchy, child_scope_ref, parent_is_hls, name_lookup) {
            continue;
        }
        let child_group = build_submodule_group(
            wave,
            lazy_source,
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
#[allow(clippy::too_many_arguments)]
fn append_hls_core_vars(
    wave: &wellen::simple::Waveform,
    lazy_source: Option<&Arc<LazyWaveSource>>,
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
                lazy_source,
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
    lazy_source: &Arc<LazyWaveSource>,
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
        Some(lazy_source),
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
            Some(lazy_source),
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
            lazy_source,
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
    lazy_source: Option<&Arc<LazyWaveSource>>,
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
        let (transitions, is_clock, is_static) = if let Some(source) = lazy_source {
            let transitions = WaveTransitions::lazy(
                Arc::clone(source),
                var.signal_ref(),
                bits,
                var_type_is_bit_vector(var.var_type()),
            );
            (transitions, false, false)
        } else {
            let transitions = decode_signal(wave, var.signal_ref(), bits, time_table_ps);
            let is_clock = bits == 1 && is_clock_signal(&display_name, &transitions);
            let is_static = transitions.len() <= 1;
            (transitions, is_clock, is_static)
        };
        let role = if is_clock {
            SignalRole::Clock
        } else {
            role_from_var_and_map(var.direction(), mapped)
        };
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
    parent_transitions: &WaveTransitions,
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
                let is_static = elem_transitions.is_static_series();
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
                let is_static = member_transitions.is_static_series();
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
    parent: &WaveTransitions,
    total_bits: u32,
    lsb: u32,
    width: u32,
) -> WaveTransitions {
    parent.slice_bits(total_bits, lsb, width)
}

fn decode_signal(
    wave: &wellen::simple::Waveform,
    signal_ref: SignalRef,
    bits: u32,
    time_table_ps: &[u64],
) -> WaveTransitions {
    let Some(signal) = wave.get_signal(signal_ref) else {
        return WaveTransitions::default();
    };
    decode_wellen_signal(signal, bits, time_table_ps)
}

fn decode_wellen_bitvec(bv: wellen::BitVecRef<'_>, bits: u32) -> SignalValueKind {
    let target_bits = bits.max(1);
    if target_bits == 1 {
        let bit = if bv.width() == 0 {
            BitState::Zero
        } else {
            BitState::from_char(bv.get_bit(0).as_ascii())
        };
        return SignalValueKind::Bit(bit);
    }
    if target_bits <= 64 {
        if let Some(bytes) = bv.be_bytes() {
            let mut val = 0u64;
            let start = bytes.len().saturating_sub(8);
            for &b in &bytes[start..] {
                val = (val << 8) | u64::from(b);
            }
            val &= mask_u64_width(target_bits as u8);
            return SignalValueKind::U64 {
                value: val,
                width: target_bits as u8,
            };
        }
        // Single pass packs 4-state bits inline while checking if the value is purely 2-state.
        let bv_w = bv.width().min(target_bits);
        let mut val = 0u64;
        let mut all_two_state = true;
        let mut inline_bytes = [0u8; 16];
        for bit_i in 0..bv_w {
            let bit = BitState::from_char(bv.get_bit(bit_i).as_ascii());
            inline_bytes[(bit_i as usize) >> 2] |= bit.code() << ((bit_i & 3) * 2);
            match bit {
                BitState::Zero => {}
                BitState::One => val |= 1u64 << bit_i,
                BitState::X | BitState::Z => all_two_state = false,
            }
        }
        return if all_two_state {
            SignalValueKind::U64 {
                value: val,
                width: target_bits as u8,
            }
        } else {
            SignalValueKind::Bits(PackedBits::from_inline(target_bits as u8, inline_bytes))
        };
    }

    let mut packed = vec![0u8; packed_byte_len(target_bits)];
    if let Some(be_bytes) = bv.be_bytes() {
        for (byte_idx, &b) in be_bytes.iter().rev().enumerate() {
            let dst_lo = byte_idx * 2;
            if dst_lo >= packed.len() {
                break;
            }
            packed[dst_lo] = EXPAND_NIBBLE_2BIT[(b & 0x0F) as usize];
            if dst_lo + 1 < packed.len() {
                packed[dst_lo + 1] = EXPAND_NIBBLE_2BIT[((b >> 4) & 0x0F) as usize];
            }
        }
    } else {
        let bv_w = bv.width().min(target_bits);
        for bit_i in 0..bv_w {
            let code = BitState::from_char(bv.get_bit(bit_i).as_ascii()).code();
            packed[(bit_i as usize) >> 2] |= code << ((bit_i & 3) * 2);
        }
    }
    SignalValueKind::Bits(PackedBits::from_packed_vec(target_bits, packed))
}

fn decode_wellen_signal(signal: &Signal, bits: u32, time_table_ps: &[u64]) -> WaveTransitions {
    WaveTransitions::from_data(decode_wellen_signal_data(signal, bits, time_table_ps))
}

fn decode_wellen_signal_data(
    signal: &Signal,
    bits: u32,
    time_table_ps: &[u64],
) -> WaveTransitionsData {
    let mut transitions: Vec<Transition> = Vec::new();
    for (time_idx, value_ref) in signal.iter_changes() {
        let Some(&time_ps) = time_table_ps.get(time_idx as usize) else {
            continue;
        };
        let value = match value_ref {
            SignalValueRef::BitVec(bv) => decode_wellen_bitvec(bv, bits),
            SignalValueRef::Real(r) => SignalValueKind::Real(r),
            SignalValueRef::String(s) => SignalValueKind::Text(s.into()),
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
    WaveTransitionsData::from_vec(transitions)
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

fn is_clock_signal(name: &str, transitions: &WaveTransitions) -> bool {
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
            if looks_like_clk_name && alternating_count >= 3 {
                return true;
            }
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

fn detect_clock_period_ps(transitions: &WaveTransitions) -> Option<u64> {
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

fn extract_rising_edges(transitions: &WaveTransitions) -> Vec<u64> {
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

fn format_u64_hex(value: u64, width: u8) -> String {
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

fn format_u64(value: u64, width: u8, radix: ValueRadix, default_signed: bool) -> String {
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
        transitions: impl Into<WaveTransitions>,
    ) -> WaveSignal {
        let transitions = transitions.into();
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
        let val = SignalValueKind::bits("11111011");
        assert_eq!(val.format(ValueRadix::Hex, false), "0xFB");
        assert_eq!(val.format(ValueRadix::UnsignedDec, false), "251");
        assert_eq!(val.format(ValueRadix::SignedDec, true), "-5");
        assert_eq!(val.format(ValueRadix::Binary, false), "0b11111011");
        assert_eq!(val.format(ValueRadix::Analog, false), "251");
        assert_eq!(val.format(ValueRadix::Analog, true), "-5");

        // >64-bit hex value (72 bits = 18 nibbles).
        let wide = SignalValueKind::bits(&format!("1010{}", "0".repeat(64) + "1101"));
        assert_eq!(wide.format(ValueRadix::Hex, false), "0xA0000000000000000D");
    }

    #[test]
    fn formats_ascii_bit_strings() {
        let ascii = SignalValueKind::bits("0100100001101001");
        assert_eq!(ascii.format(ValueRadix::Ascii, false), "\"Hi\"");

        // Non-printable bytes become `.`, and spaces stay visible.
        let non_printable = SignalValueKind::bits("000000000010000001111111");
        assert_eq!(non_printable.format(ValueRadix::Ascii, false), "\". .\"");

        // <8-bit values or four-state values fall back to hex.
        let narrow = SignalValueKind::bits("0101");
        assert_eq!(narrow.format(ValueRadix::Ascii, false), "0x5");
        let unknown = SignalValueKind::bits("01001000xxxxxxxx");
        assert_eq!(unknown.format(ValueRadix::Ascii, false), "0x48XX");
    }

    #[test]
    fn detects_and_formats_four_state_x_and_z_values() {
        let unknown = SignalValueKind::bits("0101xxxx");
        assert!(unknown.has_x());
        assert!(!unknown.has_z());
        assert!(!unknown.is_all_z());
        assert!(!unknown.is_two_state());
        assert_eq!(unknown.format(ValueRadix::Hex, false), "0x5X");
        assert_eq!(unknown.format(ValueRadix::UnsignedDec, false), "0x5X");
        assert_eq!(unknown.format(ValueRadix::SignedDec, true), "0x5X");
        assert_eq!(unknown.format(ValueRadix::Analog, false), "0x5X");

        let high_z = SignalValueKind::bits("zzzzzzzz");
        assert!(!high_z.has_x());
        assert!(high_z.has_z());
        assert!(high_z.is_all_z());
        assert!(!high_z.is_two_state());
        assert_eq!(high_z.format(ValueRadix::Hex, false), "0xZZ");

        // Partial-Z nibble formats as lowercase `z`; mixed `xz` nibble formats as `X`.
        let partial_and_mixed = SignalValueKind::bits("01z0xz01");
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

        let text = SignalValueKind::Text("IDLE".into());
        assert!(!text.is_two_state());
        assert_eq!(text.to_f64(false), None);
        assert_eq!(text.format(ValueRadix::Hex, false), "IDLE");

        let empty = SignalValueKind::bits("");
        assert!(!empty.is_all_z());
        assert_eq!(empty.to_f64(false), None);
        assert_eq!(empty.format(ValueRadix::Hex, false), "");

        // >64-bit unsigned and signed conversion to f64.
        let big_unsigned = SignalValueKind::bits(&format!("1{}", "0".repeat(64)));
        assert_eq!(big_unsigned.to_f64(false), Some(2f64.powi(64)));
        let big_signed = SignalValueKind::bits(&"1".repeat(70));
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
                    value: SignalValueKind::bits("11111100"), // -4
                },
                Transition {
                    time_ps: 20,
                    value: SignalValueKind::bits("xxxxxxxx"),
                },
                Transition {
                    time_ps: 30,
                    value: SignalValueKind::bits("00000111"), // 7
                },
            ],
        );
        assert_eq!(sig.value_at(9), None);
        assert_eq!(sig.value_at(10), sig.transitions.value_at_index(0));
        assert_eq!(sig.value_at(15), sig.transitions.value_at_index(0));
        assert_eq!(sig.value_at(20), sig.transitions.value_at_index(1));
        assert_eq!(sig.value_at(100), sig.transitions.value_at_index(2));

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
                value: SignalValueKind::bits("xxxx"),
            }],
        );
        assert_eq!(all_x.numeric_range(), None);
    }

    #[test]
    fn layout_struct_and_array_expansion_and_bit_slicing_cover_edge_cases() {
        assert_eq!(
            PackedBits::from_bit_str_normalized("101", 3).to_bit_string(),
            "101"
        );
        assert_eq!(
            PackedBits::from_bit_str_normalized("101", 5).to_bit_string(),
            "00101"
        );
        assert_eq!(
            PackedBits::from_bit_str_normalized("110101", 4).to_bit_string(),
            "0101"
        );

        // Struct with 1-bit flag (lsb 0), zero-width field (skipped), 4-bit signed field (lsb 1),
        // and nested 2x2-bit array (lsb 5). Total = 9 bits.
        let parent_transitions = WaveTransitions::from_vec(vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::bits("100111101"),
            },
            // Only the flag changes (bit 0: 1 -> 0); upper bits stay identical to test dedup.
            Transition {
                time_ps: 10,
                value: SignalValueKind::bits("100111100"),
            },
        ]);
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
            children[0].transitions.value_at_index(0),
            Some(SignalValueKind::Bit(BitState::One))
        );
        assert_eq!(
            children[0].transitions.value_at_index(1),
            Some(SignalValueKind::Bit(BitState::Zero))
        );

        // `delta` didn't change at t=10: zero-copy slice reports static and yields 1 deduplicated transition.
        assert_eq!(children[1].name, "delta");
        assert!(children[1].signed);
        assert_eq!(children[1].default_radix, ValueRadix::SignedDec);
        assert!(children[1].is_static());
        assert!(children[1].transitions.is_slice());
        assert_eq!(children[1].transitions.memory_bytes(), 0);
        assert_eq!(children[1].transitions.iter().count(), 1);
        assert_eq!(
            children[1].transitions.value_at_index(0),
            Some(SignalValueKind::bits("1110"))
        );

        assert_eq!(children[2].name, "pair");
        assert_eq!(children[2].children.len(), 2);
        assert_eq!(
            children[2].children[0].transitions.value_at_index(0),
            Some(SignalValueKind::bits("01"))
        );
        assert_eq!(
            children[2].children[1].transitions.value_at_index(0),
            Some(SignalValueKind::bits("10"))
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
        let single_parent = WaveTransitions::from_vec(vec![Transition {
            time_ps: 0,
            value: SignalValueKind::bits("10"),
        }]);
        let bit_children = expand_layout_children(
            "p",
            "top.p",
            "p",
            &bit_array,
            0,
            2,
            true,
            SignalRole::Input,
            &single_parent,
        );
        assert_eq!(bit_children.len(), 2);
        assert!(bit_children[0].signed);
        assert_eq!(
            bit_children[0].transitions.value_at_index(0),
            Some(SignalValueKind::Bit(BitState::Zero))
        );
        assert_eq!(
            bit_children[1].transitions.value_at_index(0),
            Some(SignalValueKind::Bit(BitState::One))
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
        let periodic_wt = WaveTransitions::from_vec(periodic.clone());
        let periodic_short = WaveTransitions::from_vec(periodic[..3].to_vec());
        // Periodic signal with non-clock name is still detected as a clock.
        assert!(is_clock_signal("osc_out", &periodic_wt));
        // Too few edges -> not a clock.
        assert!(!is_clock_signal("clk", &periodic_short));
        // Multi-bit transitions -> not a clock.
        let multibit = WaveTransitions::from_vec(
            (0..8)
                .map(|i| Transition {
                    time_ps: i * 5,
                    value: SignalValueKind::bits(&format!("{:02b}", i % 2)),
                })
                .collect(),
        );
        assert!(!is_clock_signal("clk", &multibit));

        // Non-periodic toggles on non-clock-named signal are rejected.
        let aperiodic = WaveTransitions::from_vec(
            [0, 2, 10, 11, 50, 55, 120, 130]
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
                .collect(),
        );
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
        let with_x_wt = WaveTransitions::from_vec(with_x.clone());
        let with_x_short = WaveTransitions::from_vec(with_x[..4].to_vec());
        assert_eq!(extract_rising_edges(&with_x_wt), vec![15, 25, 55, 65]);
        // Periods between rising edges: [10, 30, 10] -> median is 10.
        assert_eq!(detect_clock_period_ps(&with_x_wt), Some(10));
        // Fewer than 2 rising edges -> None.
        assert_eq!(detect_clock_period_ps(&with_x_short), None);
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
        assert_eq!(val.transitions.time_at(0), Some(0));
        assert_eq!(
            val.transitions.value_at_index(0),
            Some(SignalValueKind::bits("0010"))
        );
        assert_eq!(val.transitions.time_at(1), Some(20_000));
        assert_eq!(
            val.transitions.value_at_index(1),
            Some(SignalValueKind::bits("0011"))
        );

        let temp = &signals[1];
        assert_eq!(
            temp.transitions.value_at_index(0),
            Some(SignalValueKind::Real(1.5))
        );
        assert_eq!(
            temp.transitions.value_at_index(1),
            Some(SignalValueKind::Real(2.25))
        );

        let state = &signals[2];
        assert_eq!(
            state.transitions.value_at_index(0),
            Some(SignalValueKind::Text("IDLE".into()))
        );
        assert_eq!(
            state.transitions.value_at_index(1),
            Some(SignalValueKind::Text("RUN".into()))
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

        let v0 = SignalValueKind::bits("00");
        let v2 = SignalValueKind::bits("10");
        let vx = SignalValueKind::bits("1x");
        let v_unknown = SignalValueKind::bits("101");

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
                    value: SignalValueKind::bits("0000"),
                },
                Transition {
                    time_ps: 10_000,
                    value: SignalValueKind::bits("0001"),
                },
                Transition {
                    time_ps: 20_000,
                    value: SignalValueKind::bits("0010"),
                },
                Transition {
                    time_ps: 30_000,
                    value: SignalValueKind::bits("0001"),
                },
                Transition {
                    time_ps: 40_000,
                    value: SignalValueKind::bits("10x1"),
                },
                Transition {
                    time_ps: 50_000,
                    value: SignalValueKind::bits("zzzz"),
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
                    value: SignalValueKind::bits("00000101"), // +5
                },
                Transition {
                    time_ps: 10_000,
                    value: SignalValueKind::bits("11111011"), // -5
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
        assert_eq!(sigs[0].transitions.time_at(1), Some(20_000));
        assert_eq!(
            sigs[0].transitions.value_at_index(1),
            Some(SignalValueKind::Bit(BitState::One))
        );
        assert_eq!(sigs[1].transitions.len(), 3); // 0001, 0010, 1111
        assert_eq!(
            sigs[1].transitions.value_at_index(2),
            Some(SignalValueKind::bits("1111"))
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
            (1..tr.len()).all(|i| tr.time_at(i - 1) < tr.time_at(i)),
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
                    value: SignalValueKind::bits("01x1"),
                },
                Transition {
                    time_ps: 10,
                    value: SignalValueKind::bits("z101"),
                },
                Transition {
                    time_ps: 20,
                    value: SignalValueKind::bits("10"), // narrow -> "0010"
                },
            ]
            .into(),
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
            bits[2].transitions.value_at_index(0),
            Some(SignalValueKind::Bit(BitState::One))
        );
        assert_eq!(
            bits[2].transitions.value_at_index(1),
            Some(SignalValueKind::Bit(BitState::Zero))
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
        }]
        .into();
        assert!(!real_sig.can_expand_bits());

        let mut huge_sig = bus.clone();
        huge_sig.bits = MAX_EXPANDABLE_BIT_CHILDREN + 1;
        assert!(!huge_sig.can_expand_bits());
    }

    #[test]
    fn compact_u64_values_match_bits_formatting_numeric_and_bit_ops() {
        let u = SignalValueKind::from_u64(0xFB, 8);
        let b = SignalValueKind::bits("11111011");
        assert_eq!(u, b);
        assert_eq!(b, u);
        assert_eq!(u.to_u64(), Some(0xFB));
        assert_eq!(u.to_f64(false), Some(251.0));
        assert_eq!(u.to_f64(true), Some(-5.0));
        assert_eq!(u.format(ValueRadix::Hex, false), "0xFB");
        assert_eq!(u.format(ValueRadix::UnsignedDec, false), "251");
        assert_eq!(u.format(ValueRadix::SignedDec, true), "-5");
        assert_eq!(u.format(ValueRadix::Binary, false), "0b11111011");
        assert_eq!(u.bit_at(0), Some(BitState::One));
        assert_eq!(u.bit_at(2), Some(BitState::Zero));
        assert_eq!(u.bit_at(7), Some(BitState::One));

        let ascii = SignalValueKind::from_u64(0x4869, 16);
        assert_eq!(ascii.format(ValueRadix::Ascii, false), "\"Hi\"");
    }

    #[test]
    fn wave_transitions_hierarchical_summaries_are_exact_across_super_blocks() {
        // 40,000 transitions spans 40 blocks and >1 super-block (32 blocks).
        let n = 40_000usize;
        let mut raw = Vec::with_capacity(n);
        for i in 0..n {
            let value = if i == 17_777 {
                SignalValueKind::bits("0000xxxx")
            } else if i == 35_123 {
                SignalValueKind::from_u64(250, 8) // unsigned max 250, signed -6
            } else if i == 12_345 {
                SignalValueKind::from_u64(128, 8) // signed min -128
            } else {
                SignalValueKind::from_u64((i % 100) as u64, 8)
            };
            raw.push(Transition {
                time_ps: (i as u64) * 10,
                value,
            });
        }
        let series = WaveTransitions::from_vec(raw);
        assert_eq!(series.len(), n);
        assert_eq!(series.partition_point_time_le(17_777 * 10), 17_778);
        assert_eq!(series.partition_point_time_lt(17_777 * 10), 17_777);

        let global = series.global_summary().unwrap();
        assert_eq!(global.numeric_range(false), Some((0.0, 250.0)));
        assert_eq!(global.numeric_range(true), Some((-128.0, 99.0)));
        assert!(global.has_x);
        assert!(global.has_invalid_numeric);

        // Range covering the single X glitch in the middle of multiple blocks must detect it exactly.
        let glitch_range = series.summarize_index_range(500, 39_000).unwrap();
        assert!(glitch_range.has_x);
        assert_eq!(glitch_range.numeric_range(false), Some((0.0, 250.0)));
        assert_eq!(glitch_range.numeric_range(true), Some((-128.0, 99.0)));

        // Range before the glitch must report no X.
        let clean_range = series.summarize_index_range(100, 12_000).unwrap();
        assert!(!clean_range.has_x);
        assert!(!clean_range.has_invalid_numeric);
        assert_eq!(clean_range.numeric_range(false), Some((0.0, 99.0)));
    }

    #[test]
    fn streaming_waveform_builder_matches_batch_and_shares_unchanged_tracks() {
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
                name: "counter".to_owned(),
                full_path: "top.counter".to_owned(),
                lsb: 1,
                width: 8,
                signed: false,
                default_radix: ValueRadix::Hex,
            },
        ];

        let mut builder = StreamingWaveformBuilder::new(specs.clone(), 10_000, 2_048);
        let mut samples_owned = Vec::new();
        for c in 0..1_500u64 {
            let flag = u32::from(c == 0); // changes only at cycle 0 -> stays static after cycle 1
            let ctr = ((c & 0xFF) as u32) << 1;
            let words = vec![flag | ctr];
            builder.push_sample(c, &words);
            samples_owned.push((c, words));
        }

        let snap1 = builder.snapshot(&[], None, Vec::new());
        let slices: Vec<(u64, &[u32])> = samples_owned
            .iter()
            .map(|(c, w)| (*c, w.as_slice()))
            .collect();
        let batch =
            LoadedWaveform::from_hardware_capture(&specs, &slices, 10_000, None, Vec::new());

        assert_eq!(snap1.duration_ps, batch.duration_ps);
        assert_eq!(
            snap1.groups[0].signals[0].transitions,
            batch.groups[0].signals[0].transitions
        );
        assert_eq!(
            snap1.groups[0].signals[1].transitions,
            batch.groups[0].signals[1].transitions
        );

        // Push more cycles where only `counter` changes: `flag` must structurally share its block Arc.
        let flag_ptr_before = snap1.groups[0].signals[0].transitions.identity_ptr();
        builder.push_sample(1_500, &[0xAA << 1]);
        builder.advance_to_cycle(2_000);
        let snap2 = builder.snapshot(&[], None, Vec::new());
        assert_eq!(
            snap2.groups[0].signals[0].transitions.identity_ptr(),
            flag_ptr_before,
            "unchanged signal should reuse its immutable transition Arc across streaming frames"
        );
        assert_eq!(snap2.duration_ps, 2_001 * 10_000);

        // Trigger rolling eviction (> 2_048 transitions) and verify start_time_ps advances cleanly.
        for c in 2_001..5_500u64 {
            builder.push_sample(c, &[((c & 0xFF) as u32) << 1]);
        }
        let snap3 = builder.snapshot(&[], None, Vec::new());
        assert!(
            snap3.start_time_ps > 0,
            "evicted rolling stream should advance start_time_ps"
        );
        assert_eq!(snap3.duration_ps, 5_500 * 10_000);
    }

    #[test]
    fn transition_range_summary_summarize_bit_handles_constant_toggling_and_non_2state() {
        // Bit 0 always 0, bit 1 always 1, bit 2 toggles 0/1, bit 3 always 1 then 0.
        let values = [0b1010u64, 0b1110, 0b0010, 0b0110];
        let transitions: Vec<Transition> = values
            .iter()
            .enumerate()
            .map(|(i, &v)| Transition {
                time_ps: (i as u64) * 10,
                value: SignalValueKind::from_u64(v, 4),
            })
            .collect();
        let series = WaveTransitions::from_vec(transitions);
        let summary = series.global_summary().unwrap();

        assert_eq!(summary.summarize_bit(0), Some(Some(BitState::Zero)));
        assert_eq!(summary.summarize_bit(1), Some(Some(BitState::One)));
        assert_eq!(summary.summarize_bit(2), Some(None));
        assert_eq!(summary.summarize_bit(3), Some(None));
        assert_eq!(summary.summarize_bit(64), None);

        // Subrange [0..2] has bit 3 constant 1, bit 2 toggling.
        let head = series.summarize_index_range(0, 2).unwrap();
        assert_eq!(head.summarize_bit(3), Some(Some(BitState::One)));
        assert_eq!(head.summarize_bit(2), Some(None));

        // 4-state X/Z disables O(1) 2-state bit summary and returns None so caller inspects transitions.
        let with_x = WaveTransitions::from_vec(vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::from_u64(0b0010, 4),
            },
            Transition {
                time_ps: 10,
                value: SignalValueKind::bits("00x0"),
            },
        ]);
        assert_eq!(with_x.global_summary().unwrap().summarize_bit(1), None);
    }

    #[test]
    fn wave_transitions_advance_dense_index_leaps_super_blocks_and_stops_at_wide_gap() {
        // Build 40,000 transitions (> 1 super-block of 32,768) with 10 ps spacing everywhere
        // EXCEPT a wide 500 ps gap between transition 34_123 and 34_124.
        let n = 40_000usize;
        let gap_idx = 34_123usize;
        let mut raw = Vec::with_capacity(n);
        let mut t = 0u64;
        for i in 0..n {
            raw.push(Transition {
                time_ps: t,
                value: SignalValueKind::from_u64((i & 0xFF) as u64, 8),
            });
            t += if i == gap_idx { 500 } else { 10 };
        }
        let series = WaveTransitions::from_vec(raw);

        // max_gap_ps = 100 ps should leap straight across the first super-block, then stop
        // cleanly at `gap_idx` without skipping over the 500 ps gap.
        assert_eq!(series.advance_dense_index(0, n, 100), gap_idx);

        // Starting right after the wide gap should advance all the way to the end of the dense run.
        assert_eq!(series.advance_dense_index(gap_idx + 1, n, 100), n - 1);

        // With a threshold larger than 500 ps, the entire series is skipped in O(log N).
        assert_eq!(series.advance_dense_index(0, n, 1_000), n - 1);

        // Respects end_idx bound even when transitions after end_idx are dense.
        assert_eq!(series.advance_dense_index(5, 33_000, 100), 32_999);
    }

    #[test]
    fn loads_four_state_multibit_vcd_transitioning_to_asymmetric_two_state_values() {
        // Multi-bit VCD signal with x/z forces wellen 4-state storage (be_bytes() == None),
        // exercising the BitVecRef::get_bit(bit_i) two-state fast path on asymmetric values.
        let vcd = TempVcd::write(
            "four_state_bus.vcd",
            "\
$timescale 1ns $end
$scope module tb $end
$var wire 4 ! bus [3:0] $end
$upscope $end
$enddefinitions $end
#0
bxxxx !
#10
b0001 !
#20
b1000 !
#30
b10z0 !
#40
b0101 !
",
        );
        let wave = load_waveform(vcd.path(), &WaveformLoadOptions::default()).unwrap();
        let bus = &wave.groups[0].signals[0];
        assert_eq!(bus.name, "bus");
        assert_eq!(bus.bits, 4);

        assert_eq!(bus.value_at(0), Some(SignalValueKind::bits("xxxx")));
        assert_eq!(
            bus.value_at(10_000),
            Some(SignalValueKind::from_u64(0b0001, 4))
        );
        assert_eq!(bus.value_at(10_000).and_then(|v| v.to_u64()), Some(1));
        assert_eq!(
            bus.value_at(20_000),
            Some(SignalValueKind::from_u64(0b1000, 4))
        );
        assert_eq!(bus.value_at(20_000).and_then(|v| v.to_u64()), Some(8));
        assert_eq!(bus.value_at(30_000), Some(SignalValueKind::bits("10z0")));
        assert_eq!(
            bus.value_at(40_000),
            Some(SignalValueKind::from_u64(0b0101, 4))
        );
        assert_eq!(bus.value_at(40_000).and_then(|v| v.to_u64()), Some(5));
    }

    #[test]
    fn columnar_transition_block_round_trips_all_types_and_slashes_memory() {
        let n = 10_000usize;

        // 1. 1-bit two-state clock with delta timestamps: ~4.125 B + ~1.33 B summary = < 6.5 B/transition.
        let bit2_raw: Vec<Transition> = (0..n)
            .map(|i| Transition {
                time_ps: (i as u64) * 5_000,
                value: SignalValueKind::Bit(if i % 2 == 0 {
                    BitState::Zero
                } else {
                    BitState::One
                }),
            })
            .collect();
        let bit2 = WaveTransitions::from_vec(bit2_raw.clone());
        assert_eq!(bit2, bit2_raw);
        assert!(
            bit2.memory_bytes() < n * 7,
            "1-bit 2-state columnar storage should be < 7 B/transition (got {} B for {n})",
            bit2.memory_bytes()
        );
        assert_eq!(bit2.partition_point_time_le(25_000), 6);
        assert_eq!(bit2.partition_point_time_lt(25_000), 5);
        assert_eq!(bit2.bit_at(5, 0), Some(BitState::One));
        assert_eq!(bit2.bit_at(6, 0), Some(BitState::Zero));

        // 2. 1-bit four-state signal (0/1/X/Z packed 2 bits/transition).
        let bit4_raw: Vec<Transition> = (0..256)
            .map(|i| Transition {
                time_ps: (i as u64) * 100,
                value: SignalValueKind::Bit(match i % 4 {
                    0 => BitState::Zero,
                    1 => BitState::One,
                    2 => BitState::X,
                    _ => BitState::Z,
                }),
            })
            .collect();
        let bit4 = WaveTransitions::from_vec(bit4_raw.clone());
        assert_eq!(bit4, bit4_raw);
        assert_eq!(bit4.bit_at(2, 0), Some(BitState::X));
        assert_eq!(bit4.bit_at(3, 0), Some(BitState::Z));

        // 3. 8-bit, 16-bit, 32-bit, 64-bit, Real, and wide-span (> u32::MAX ps) AbsoluteU64 blocks.
        let u8_raw: Vec<Transition> = (0..n)
            .map(|i| Transition {
                time_ps: (i as u64) * 10_000,
                value: SignalValueKind::from_u64((i & 0xFF) as u64, 8),
            })
            .collect();
        let u8_series = WaveTransitions::from_vec(u8_raw.clone());
        assert_eq!(u8_series, u8_raw);
        assert!(
            u8_series.memory_bytes() < n * 8,
            "8-bit columnar storage should be < 8 B/transition (got {} B for {n})",
            u8_series.memory_bytes()
        );
        assert_eq!(u8_series.to_f64_at(255, false), Some(255.0));
        assert_eq!(u8_series.to_f64_at(255, true), Some(-1.0));
        assert_eq!(u8_series.bit_at(0b1010_0100, 2), Some(BitState::One));
        assert_eq!(u8_series.bit_at(0b1010_0100, 0), Some(BitState::Zero));

        let u16_raw: Vec<Transition> = (0..32)
            .map(|i| Transition {
                time_ps: (i as u64) * 1_000,
                value: SignalValueKind::from_u64((i as u64) * 513, 12),
            })
            .collect();
        assert_eq!(WaveTransitions::from_vec(u16_raw.clone()), u16_raw);

        let u32_raw: Vec<Transition> = (0..32)
            .map(|i| Transition {
                time_ps: (i as u64) * 1_000,
                value: SignalValueKind::from_u64(0x1234_0000 + i as u64, 32),
            })
            .collect();
        assert_eq!(WaveTransitions::from_vec(u32_raw.clone()), u32_raw);

        // Wide timestamp span (> u32::MAX ps in a single block) exercises AbsoluteU64 fallback.
        let wide_time_raw = vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::from_u64(0xDEAD_BEEF_CAFE_0001, 64),
            },
            Transition {
                time_ps: u64::from(u32::MAX) + 50_000,
                value: SignalValueKind::from_u64(0xDEAD_BEEF_CAFE_0002, 64),
            },
            Transition {
                time_ps: u64::from(u32::MAX) * 2 + 100_000,
                value: SignalValueKind::from_u64(0xDEAD_BEEF_CAFE_0003, 64),
            },
        ];
        let wide_time = WaveTransitions::from_vec(wide_time_raw.clone());
        assert_eq!(wide_time, wide_time_raw);
        assert_eq!(
            wide_time.partition_point_time_le(u64::from(u32::MAX) + 50_000),
            2
        );
        assert_eq!(
            wide_time.partition_point_time_lt(u64::from(u32::MAX) + 50_000),
            1
        );

        // Real column round-trip + to_f64_at.
        let real_raw = vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::Real(-1.25),
            },
            Transition {
                time_ps: 100,
                value: SignalValueKind::Real(3.5),
            },
        ];
        let real_series = WaveTransitions::from_vec(real_raw.clone());
        assert_eq!(real_series, real_raw);
        assert_eq!(real_series.to_f64_at(1, false), Some(3.5));
    }

    #[test]
    fn load_waveform_lazily_decodes_collapsed_submodules_on_demand() {
        let vcd = TempVcd::write(
            "lazy_submodules.vcd",
            "\
$timescale 1ns $end
$scope module top $end
  $var wire 1 ! clk $end
  $var wire 8 \" led [7:0] $end
  $var reg 8 # internal_cnt [7:0] $end
  $scope module sub_a $end
    $var wire 8 $ alpha [7:0] $end
    $var wire 8 % beta [7:0] $end
  $upscope $end
  $scope module sub_b $end
    $var wire 8 & gamma [7:0] $end
  $upscope $end
$upscope $end
$enddefinitions $end
#0
0!
b00000000 \"
b00000001 #
b00010000 $
b00100000 %
b00110000 &
#5
1!
#10
0!
b00000001 \"
b00000010 #
b00010001 $
b00100001 %
#15
1!
#20
0!
#25
1!
#30
0!
",
        );
        let ports = vec![
            PortShape {
                lucid_name: "clk".to_owned(),
                sv_name: "clk".to_owned(),
                direction: "input".to_owned(),
                signed: false,
                bits: 1,
                layout: Layout::Bits,
            },
            PortShape {
                lucid_name: "led".to_owned(),
                sv_name: "led".to_owned(),
                direction: "output".to_owned(),
                signed: false,
                bits: 8,
                layout: Layout::Bits,
            },
        ];
        let wave = load_waveform(
            vcd.path(),
            &WaveformLoadOptions {
                style: ScopeStyle::Dut,
                target_module: Some("top"),
                ports: &ports,
                name_map: None,
                sim_time_ps_hint: 0,
            },
        )
        .unwrap();

        // Root ports are eagerly loaded and clock period is detected immediately.
        assert_eq!(wave.clock_period_ps, Some(10_000));
        let ports_group = wave.groups.iter().find(|g| g.id == "ports").unwrap();
        assert!(
            ports_group
                .signals
                .iter()
                .all(|s| s.transitions.is_loaded())
        );

        // Collapsed internal group and all submodule signals must stay unloaded (0 transition bytes).
        let internal_group = wave.groups.iter().find(|g| g.id == "internal").unwrap();
        let internal_cnt = &internal_group.signals[0];
        assert!(internal_cnt.transitions.is_lazy());
        assert!(!internal_cnt.transitions.is_loaded());
        assert_eq!(internal_cnt.transitions.memory_bytes(), 0);
        // Checking can_expand_bits() must not force lazy decoding.
        assert!(internal_cnt.can_expand_bits());
        assert!(!internal_cnt.transitions.is_loaded());

        let subs_group = wave.groups.iter().find(|g| g.id == "submodules").unwrap();
        let sub_a = &subs_group.subgroups[0];
        let sub_b = &subs_group.subgroups[1];
        let alpha = &sub_a.signals[0];
        let beta = &sub_a.signals[1];
        let gamma = &sub_b.signals[0];
        assert!(!alpha.transitions.is_loaded());
        assert!(!beta.transitions.is_loaded());
        assert!(!gamma.transitions.is_loaded());
        assert_eq!(alpha.transitions.memory_bytes(), 0);

        // Accessing `alpha` decodes ONLY `alpha`, leaving `beta`, `gamma`, and `internal_cnt` unloaded.
        assert_eq!(
            alpha.value_at(10_000),
            Some(SignalValueKind::from_u64(0x11, 8))
        );
        assert!(!alpha.is_static());
        assert!(alpha.transitions.is_loaded());
        assert!(alpha.transitions.memory_bytes() > 0);
        assert!(!beta.transitions.is_loaded());
        assert!(!gamma.transitions.is_loaded());
        assert!(!internal_cnt.transitions.is_loaded());

        // `gamma` only ever had 1 value -> lazy `is_static()` returns true on demand.
        assert!(gamma.is_static());
        assert!(gamma.transitions.is_loaded());
        assert_eq!(gamma.value_at(0), Some(SignalValueKind::from_u64(0x30, 8)));
    }

    #[test]
    fn zero_copy_struct_and_array_slices_share_parent_without_duplicating_memory() {
        // 4,096 transitions on a 24-bit packed struct:
        // - `fast` (lsb 0, 8 bits): increments every transition
        // - `slow` (lsb 8, 8 bits): changes every 1,000 transitions
        // - `const_arr` (lsb 16, 2 x 4 bits): stays constant `[0xA, 0x5]`
        let n = 4_096usize;
        let raw: Vec<Transition> = (0..n)
            .map(|i| {
                let fast = (i & 0xFF) as u64;
                let slow = ((i / 1_000) & 0xFF) as u64;
                let arr = 0x5Au64; // [0]=0xA, [1]=0x5
                Transition {
                    time_ps: (i as u64) * 10,
                    value: SignalValueKind::from_u64(fast | (slow << 8) | (arr << 16), 24),
                }
            })
            .collect();
        let parent = WaveTransitions::from_vec(raw);
        assert!(parent.memory_bytes() > 0);

        let layout = Layout::Struct {
            members: vec![
                ("fast".to_owned(), 0, 8, false, Layout::Bits),
                ("slow".to_owned(), 8, 8, false, Layout::Bits),
                (
                    "const_arr".to_owned(),
                    16,
                    8,
                    false,
                    Layout::Array {
                        len: 2,
                        stride: 4,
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
            24,
            false,
            SignalRole::Output,
            &parent,
        );
        assert_eq!(children.len(), 3);
        let fast = &children[0];
        let slow = &children[1];
        let arr = &children[2];
        let arr0 = &arr.children[0];
        let arr1 = &arr.children[1];

        // Every direct and nested child must own 0 transition bytes (100% shared with parent).
        for child in [fast, slow, arr, arr0, arr1] {
            assert!(child.transitions.is_slice());
            assert_eq!(child.transitions.memory_bytes(), 0);
        }

        // Exact values, staticness, deduplicated iteration, and edge navigation.
        assert!(!fast.is_static());
        assert!(!slow.is_static());
        assert!(arr.is_static());
        assert!(arr0.is_static());
        assert!(arr1.is_static());
        assert_eq!(
            arr0.value_at(25_000),
            Some(SignalValueKind::from_u64(0xA, 4))
        );
        assert_eq!(
            arr1.value_at(25_000),
            Some(SignalValueKind::from_u64(0x5, 4))
        );
        assert_eq!(arr0.transitions.iter().count(), 1);
        assert_eq!(slow.transitions.iter().count(), 5); // changes at 0, 1000, 2000, 3000, 4000
        assert_eq!(slow.next_edge(0), Some(10_000));
        assert_eq!(slow.next_edge(10_000), Some(20_000));
        assert_eq!(slow.prev_edge(15_000), Some(10_000));
        assert_eq!(slow.prev_edge(10_000), Some(0));

        // Hierarchical summaries on constant slice ranges are exact in O(1).
        let slow_mid = slow
            .transitions
            .summarize_index_range(1_000, 2_000)
            .unwrap();
        assert_eq!(slow_mid.bits_or, 1);
        assert_eq!(slow_mid.bits_and, 1);
        assert_eq!(slow_mid.numeric_range(false), Some((1.0, 1.0)));
    }

    #[test]
    fn packed_two_bit_wide_and_four_state_storage_slashes_memory_and_round_trips() {
        // SignalValueKind stays compact (24 bytes, down from 32 bytes).
        assert_eq!(std::mem::size_of::<SignalValueKind>(), 24);

        // <=64-bit 4-state PackedBits stays completely inline (0 heap bytes).
        let inline_64 = PackedBits::from_bit_str(&format!("10xz{}", "01xz".repeat(15)));
        assert_eq!(inline_64.width(), 64);
        assert_eq!(inline_64.heap_bytes(), 0);
        assert!(inline_64.has_x());
        assert!(inline_64.has_z());
        assert!(!inline_64.is_all_z());
        assert!(!inline_64.is_two_state());
        assert_eq!(inline_64.bit_at(0), BitState::Z);
        assert_eq!(inline_64.bit_at(1), BitState::X);
        assert_eq!(inline_64.bit_at(2), BitState::One);
        assert_eq!(inline_64.bit_at(3), BitState::Zero);
        assert_eq!(inline_64.bit_at(63), BitState::One);
        assert_eq!(inline_64.bit_at(64), BitState::Zero);

        // Partial-byte all-Z checks (width not a multiple of 4).
        let all_z_5 = PackedBits::from_bit_str("zzzzz");
        assert!(all_z_5.is_all_z());
        assert!(all_z_5.has_z());
        assert!(!all_z_5.has_x());
        assert_eq!(
            SignalValueKind::Bits(all_z_5).format(ValueRadix::Hex, false),
            "0xZZ"
        );

        // >64-bit 128-bit PackedBits uses exact 32 heap bytes (2 bits/bit vs 128 B ASCII).
        let wide_2state_str = format!("1010{}1101", "0".repeat(120));
        let wide_2state = PackedBits::from_bit_str(&wide_2state_str);
        assert_eq!(wide_2state.width(), 128);
        assert_eq!(wide_2state.heap_bytes(), 32);
        assert!(wide_2state.is_two_state());
        assert!(!wide_2state.has_x());
        assert!(!wide_2state.has_z());
        assert_eq!(wide_2state.to_u64(), None);
        assert_eq!(wide_2state.to_bit_string(), wide_2state_str);
        let wide_val = SignalValueKind::Bits(wide_2state);
        assert_eq!(
            wide_val.format(ValueRadix::Hex, false),
            "0xA000000000000000000000000000000D"
        );
        assert_eq!(
            wide_val.format(ValueRadix::Binary, false),
            format!("0b{wide_2state_str}")
        );
        assert!(wide_val.matches_query(
            &parse_value_query("0xA000000000000000000000000000000D", None).unwrap(),
            false
        ));

        // 128-bit 4-state columnar block: 4,096 transitions must stay < 40 B/transition
        // (4 B delta time + 32 B packed 2-bit data + ~1.3 B summaries vs 168 B/transition before).
        let n = 4_096usize;
        let mut wide_transitions = Vec::with_capacity(n);
        for i in 0..n {
            let pat = match i % 4 {
                0 => format!("1010{}0011", "0".repeat(120)),
                1 => format!("xxxx{}zzzz", "10".repeat(60)),
                2 => format!("0101{}1100", "1".repeat(120)),
                _ => "z".repeat(128),
            };
            wide_transitions.push(Transition {
                time_ps: (i as u64) * 1_000,
                value: SignalValueKind::bits(&pat),
            });
        }
        let wide_series = WaveTransitions::from_vec(wide_transitions);
        let wide_bpt = wide_series.memory_bytes() as f64 / n as f64;
        assert!(
            wide_bpt < 40.0,
            "128-bit 4-state bus should be < 40 B/transition (was {wide_bpt:.2})"
        );
        assert_eq!(
            wide_series
                .value_at_index(0)
                .unwrap()
                .format(ValueRadix::Hex, false),
            "0xA0000000000000000000000000000003"
        );
        assert!(wide_series.value_at_index(1).unwrap().has_x());
        assert!(wide_series.value_at_index(1).unwrap().has_z());
        assert!(wide_series.value_at_index(3).unwrap().is_all_z());
        assert_eq!(wide_series.bit_at(1, 0), Some(BitState::Z));
        assert_eq!(wide_series.bit_at(1, 127), Some(BitState::X));

        // Zero-copy slice of a 128-bit Packed4State series extracts exact lower and upper halves.
        let low_slice = wide_series.slice_bits(128, 0, 8);
        let high_slice = wide_series.slice_bits(128, 120, 8);
        assert_eq!(low_slice.memory_bytes(), 0);
        assert_eq!(
            low_slice.value_at_index(0),
            Some(SignalValueKind::from_u64(0x03, 8))
        );
        assert_eq!(
            high_slice.value_at_index(0),
            Some(SignalValueKind::from_u64(0xA0, 8))
        );
        assert_eq!(
            high_slice.value_at_index(1),
            Some(SignalValueKind::bits("xxxx1010"))
        );
        assert!(low_slice.value_at_index(3).unwrap().is_all_z());

        // 8-bit mixed 2-state + 4-state block packs into Packed4State at 2 B/transition
        // (< 9 B/transition total vs 48 B/transition before) and decodes 2-state entries as U64.
        let mut mixed_8 = Vec::with_capacity(n);
        for i in 0..n {
            let value = if i % 256 == 0 {
                SignalValueKind::bits("0000xxxx")
            } else {
                SignalValueKind::from_u64((i & 0xFF) as u64, 8)
            };
            mixed_8.push(Transition {
                time_ps: (i as u64) * 500,
                value,
            });
        }
        let mixed_series = WaveTransitions::from_vec(mixed_8);
        let mixed_bpt = mixed_series.memory_bytes() as f64 / n as f64;
        assert!(
            mixed_bpt < 9.0,
            "8-bit mixed 4-state bus should be < 9 B/transition (was {mixed_bpt:.2})"
        );
        assert_eq!(
            mixed_series.value_at_index(0),
            Some(SignalValueKind::bits("0000xxxx"))
        );
        assert_eq!(
            mixed_series.value_at_index(5),
            Some(SignalValueKind::U64 { value: 5, width: 8 })
        );
        assert_eq!(mixed_series.to_f64_at(0, false), None);
        assert_eq!(mixed_series.to_f64_at(255, true), Some(-1.0));
        assert_eq!(mixed_series.to_f64_at(255, false), Some(255.0));

        // Direct VCD decoding of wide (>64-bit) 2-state and 4-state signals via wellen.
        let vcd = r#"$timescale 1ns $end
$scope module TOP $end
$scope module wide_dut $end
$var wire 128 ! wide_bus $end
$var wire 8 " state_bus $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
bxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx !
bxxxx0101 "
#10
b10100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001101 !
b10100101 "
#20
bzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz !
bzzzzzzzz "
"#;
        let file = TempVcd::write("wide_4state.vcd", vcd);
        let wf = load_waveform(
            file.path(),
            &WaveformLoadOptions {
                style: ScopeStyle::Dut,
                target_module: Some("wide_dut"),
                ports: &[],
                name_map: None,
                sim_time_ps_hint: 0,
            },
        )
        .unwrap();
        let wide_sig = wf
            .groups
            .iter()
            .flat_map(|g| g.signals.iter())
            .find(|s| s.name == "wide_bus")
            .unwrap();
        let state_sig = wf
            .groups
            .iter()
            .flat_map(|g| g.signals.iter())
            .find(|s| s.name == "state_bus")
            .unwrap();
        assert!(wide_sig.value_at(0).unwrap().has_x());
        assert_eq!(
            wide_sig
                .value_at(10_000)
                .unwrap()
                .format(ValueRadix::Hex, false),
            "0xA000000000000000000000000000000D"
        );
        assert!(wide_sig.value_at(20_000).unwrap().is_all_z());
        assert_eq!(
            state_sig
                .value_at(0)
                .unwrap()
                .format(ValueRadix::Hex, false),
            "0xX5"
        );
        assert_eq!(
            state_sig.value_at(10_000),
            Some(SignalValueKind::U64 {
                value: 0xA5,
                width: 8
            })
        );
        assert!(state_sig.value_at(20_000).unwrap().is_all_z());
    }

    #[test]
    fn bit_slice_wide_and_four_state_summaries_never_miss_pulses_or_xz() {
        // 128-bit parent with 1,000 transitions where upper slice [120..128) pulses at index 1
        // and goes X at index 3 (both between old stride samples).
        let mut transitions = Vec::with_capacity(1_000);
        for i in 0..1_000usize {
            let hi = match i {
                1 => "11111111", // 255 pulse at index 1
                3 => "xxxx0000", // X glitch at index 3
                _ => "00000001", // steady 1 everywhere else
            };
            let lo = format!("{:08b}", (i & 0xFF) as u8);
            let full = format!("{hi}{}{lo}", "0".repeat(112));
            transitions.push(Transition {
                time_ps: (i as u64) * 10,
                value: SignalValueKind::bits(&full),
            });
        }
        let parent = WaveTransitions::from_vec(transitions);
        let hi_slice = parent.slice_bits(128, 120, 8);

        // Must never falsely mark toggling/X slice as static.
        assert!(!hi_slice.is_static_series());
        let range = hi_slice.summarize_index_range(0, 1_000).unwrap();
        assert!(range.has_x);
        assert!(range.has_invalid_numeric);
        assert!(!range.has_exact_u64_bits);
        assert_eq!(range.numeric_range(false), Some((1.0, 255.0)));

        let global = hi_slice.global_summary().unwrap();
        assert!(global.has_x);
        assert_eq!(global.numeric_range(false), Some((1.0, 255.0)));

        // >4,096 transitions on a 4-state parent with a single pulse at index 1:
        // global_summary() and is_static_series() stay exact, while bounded summarize_index_range
        // must never falsely claim has_exact_u64_bits == true or hide parent has_x/has_z.
        let big_n = 5_000usize;
        let mut big_4state = Vec::with_capacity(big_n);
        for i in 0..big_n {
            let value = match i {
                1 => SignalValueKind::bits("01010000"), // upper nibble pulses to 0x5
                2 => SignalValueKind::bits("0000xxxx"), // lower nibble goes X
                _ => SignalValueKind::from_u64((i & 0x0F) as u64, 8),
            };
            big_4state.push(Transition {
                time_ps: (i as u64) * 10,
                value,
            });
        }
        let big_parent = WaveTransitions::from_vec(big_4state);
        let upper_nibble = big_parent.slice_bits(8, 4, 4);
        assert!(!upper_nibble.is_static_series());
        let big_global = upper_nibble.global_summary().unwrap();
        assert_eq!(big_global.numeric_range(false), Some((0.0, 5.0)));
        assert!(!big_global.has_x);
        let big_range = upper_nibble.summarize_index_range(0, big_n).unwrap();
        assert!(!big_range.has_exact_u64_bits);
        assert!(big_range.has_x);
        assert!(big_range.has_invalid_numeric);
    }

    #[test]
    fn bit_at_out_of_bounds_parity_and_non_nibble_wide_packed_bits() {
        // bit_at parity across U8, U16, U32, U64, Packed4State, Generic, and BitSliceTrack:
        // multi-bit vectors read BitState::Zero at bit_pos >= width, matching SignalValueKind::bit_at.
        let u8_series = WaveTransitions::from_vec(vec![Transition {
            time_ps: 0,
            value: SignalValueKind::from_u64(0xA5, 8),
        }]);
        let packed_series = WaveTransitions::from_vec(vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::from_u64(0xA5, 8),
            },
            Transition {
                time_ps: 10,
                value: SignalValueKind::bits("1010xxxx"),
            },
        ]);
        let generic_series = WaveTransitions::from_vec(vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::from_u64(0xA5, 8),
            },
            Transition {
                time_ps: 10,
                value: SignalValueKind::Text("MIXED".into()),
            },
        ]);
        let slice_4 = u8_series.slice_bits(8, 0, 4);
        let slice_1 = u8_series.slice_bits(8, 0, 1);

        assert_eq!(u8_series.bit_at(0, 10), Some(BitState::Zero));
        assert_eq!(packed_series.bit_at(0, 10), Some(BitState::Zero));
        assert_eq!(generic_series.bit_at(0, 10), Some(BitState::Zero));
        assert_eq!(slice_4.bit_at(0, 10), Some(BitState::Zero));
        // 1-bit slices match SignalValueKind::Bit::bit_at (None for bit_pos > 0).
        assert_eq!(slice_1.bit_at(0, 0), Some(BitState::One));
        assert_eq!(slice_1.bit_at(0, 1), None);
        // slice_signal_value on 1-bit value with lsb > 0 yields Zero.
        assert_eq!(
            slice_signal_value(&SignalValueKind::Bit(BitState::One), 4, 1, 1),
            SignalValueKind::Bit(BitState::Zero)
        );

        // Non-multiple-of-4 >64-bit widths (65-bit and 70-bit).
        let u65_str = format!("1{}1", "0".repeat(63)); // 2^64 + 1
        let u65 = SignalValueKind::bits(&u65_str);
        assert_eq!(u65.to_u64(), None);
        assert_eq!(u65.format(ValueRadix::Hex, false), "0x10000000000000001");
        assert_eq!(
            u65.format(ValueRadix::UnsignedDec, false),
            "18446744073709551617"
        );
        assert!(u65.matches_query(
            &parse_value_query("18446744073709551617", None).unwrap(),
            false
        ));

        let s70_neg1 = SignalValueKind::bits(&"1".repeat(70)); // -1 in 70-bit two's complement
        assert_eq!(s70_neg1.format(ValueRadix::SignedDec, true), "-1");
        assert_eq!(s70_neg1.to_f64(true), Some(-1.0));
        assert!(s70_neg1.matches_query(&parse_value_query("-1", None).unwrap(), true));

        let s70_neg5 = SignalValueKind::bits(&format!("{}1011", "1".repeat(66))); // -5
        assert_eq!(s70_neg5.format(ValueRadix::SignedDec, true), "-5");
        assert_eq!(s70_neg5.to_f64(true), Some(-5.0));
        assert!(s70_neg5.matches_query(&parse_value_query("-5", None).unwrap(), true));
    }
}
