use num_bigint::{BigInt, BigUint, Sign};

use crate::value::{SignalValueKind, ValueRadix, format_u64, mask_u64_width, sign_extend_u64};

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
    pub(crate) const fn as_lower_char(self) -> char {
        match self {
            Self::Zero => '0',
            Self::One => '1',
            Self::X => 'x',
            Self::Z => 'z',
        }
    }

    /// Packs this logic level into a 2-bit code (`00=0, 01=1, 10=X, 11=Z`).
    #[inline]
    pub(crate) const fn code(self) -> u8 {
        match self {
            Self::Zero => 0,
            Self::One => 1,
            Self::X => 2,
            Self::Z => 3,
        }
    }

    /// Unpacks a 2-bit code (`00=0, 01=1, 10=X, 11=Z`) into a [`BitState`].
    #[inline]
    pub(crate) const fn from_code(code: u8) -> Self {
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
pub(crate) const EXPAND_NIBBLE_2BIT: [u8; 16] = [
    0x00, 0x01, 0x04, 0x05, 0x10, 0x11, 0x14, 0x15, 0x40, 0x41, 0x44, 0x45, 0x50, 0x51, 0x54, 0x55,
];

#[inline]
pub(crate) const fn packed_byte_len(width: u32) -> usize {
    (width as usize).div_ceil(4)
}

#[inline]
pub(crate) const fn packed_last_byte_mask(width: u32) -> u8 {
    let rem = (width & 3) as u8;
    if rem == 0 {
        0xFF
    } else {
        (1u8 << (rem * 2)) - 1
    }
}

#[inline]
pub(crate) fn packed_slice_is_two_state(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| (b & 0xAA) == 0)
}

#[inline]
pub(crate) fn packed_slice_has_x(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .any(|&b| ((b & 0xAA) & !((b & 0x55) << 1)) != 0)
}

#[inline]
pub(crate) fn packed_slice_has_z(bytes: &[u8]) -> bool {
    bytes.iter().any(|&b| ((b & 0xAA) & ((b & 0x55) << 1)) != 0)
}

#[inline]
pub(crate) fn packed_slice_is_all_z(width: u32, bytes: &[u8]) -> bool {
    if width == 0 {
        return false;
    }
    let Some((&last, init)) = bytes.split_last() else {
        return false;
    };
    init.iter().all(|&b| b == 0xFF) && last == packed_last_byte_mask(width)
}

#[inline]
pub(crate) fn packed_slice_bit_code(bytes: &[u8], bit_pos: usize) -> u8 {
    (bytes[bit_pos >> 2] >> ((bit_pos & 3) * 2)) & 3
}

#[inline]
pub(crate) fn write_packed_bit_code(bytes: &mut [u8], bit_pos: usize, code: u8) {
    bytes[bit_pos >> 2] |= (code & 3) << ((bit_pos & 3) * 2);
}

#[inline]
pub(crate) fn packed_slice_to_u64(width: u32, bytes: &[u8]) -> Option<u64> {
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

/// Converts a two-state 2-bit-packed vector directly to `f64` without heap allocations
/// or `BigUint` string formatting, supporting arbitrary widths (`> 64` bits) and signed
/// two's-complement interpretation.
#[inline]
pub(crate) fn packed_slice_to_f64(width: u32, bytes: &[u8], signed: bool) -> Option<f64> {
    if width == 0 || !packed_slice_is_two_state(bytes) {
        return None;
    }
    if width <= 64 {
        let raw = packed_slice_to_u64(width, bytes)?;
        return Some(if signed {
            sign_extend_u64(raw, width as u8) as f64
        } else {
            raw as f64
        });
    }
    let w = width as usize;
    if signed && packed_slice_bit_code(bytes, w - 1) == 1 {
        // Negative two's-complement value: -((!x) + 1).
        let msb_zero = (0..w - 1)
            .rev()
            .find(|&bit_i| packed_slice_bit_code(bytes, bit_i) == 0);
        let Some(msb_zero) = msb_zero else {
            return Some(-1.0);
        };
        if msb_zero >= 1024 {
            return Some(f64::NEG_INFINITY);
        }
        let low = msb_zero.saturating_sub(63);
        let mut mag = 0u64;
        for bit_i in (low..=msb_zero).rev() {
            mag = (mag << 1) | u64::from(packed_slice_bit_code(bytes, bit_i) == 0);
        }
        let full_bytes = low >> 2;
        let carry = bytes[..full_bytes].iter().all(|&b| b == 0)
            && ((full_bytes * 4)..low).all(|i| packed_slice_bit_code(bytes, i) == 0);
        if carry {
            if let Some(inc) = mag.checked_add(1) {
                mag = inc;
            } else {
                return Some(-2.0_f64.powi((msb_zero + 1) as i32));
            }
        }
        return Some(-(mag as f64) * 2.0_f64.powi(low as i32));
    }

    // Unsigned or non-negative signed value: scan from top non-zero packed byte.
    let mut msb: Option<usize> = None;
    for (byte_idx, &b) in bytes.iter().enumerate().rev() {
        if b == 0 {
            continue;
        }
        let base = byte_idx * 4;
        let hi = (base + 4).min(w);
        for bit_i in (base..hi).rev() {
            if packed_slice_bit_code(bytes, bit_i) == 1 {
                msb = Some(bit_i);
                break;
            }
        }
        if msb.is_some() {
            break;
        }
    }
    let Some(msb) = msb else {
        return Some(0.0);
    };
    if msb >= 1024 {
        return Some(f64::INFINITY);
    }
    let low = msb.saturating_sub(63);
    let mut mag = 0u64;
    for bit_i in (low..=msb).rev() {
        mag = (mag << 1) | u64::from(packed_slice_bit_code(bytes, bit_i) == 1);
    }
    Some((mag as f64) * 2.0_f64.powi(low as i32))
}

#[inline]
pub(crate) fn write_u64_to_packed_slice(value: u64, width: u32, dst: &mut [u8]) {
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
    pub(crate) fn from_inline(width: u8, mut bytes: [u8; 16]) -> Self {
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
    pub(crate) fn from_packed_vec(width: u32, mut data: Vec<u8>) -> Self {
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
    pub(crate) fn from_packed_slice(width: u32, src: &[u8]) -> Self {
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
    pub(crate) fn as_packed_bytes(&self) -> &[u8] {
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

    pub(crate) fn to_biguint(&self) -> Option<BigUint> {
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

    pub(crate) fn to_signed_bigint(&self) -> Option<BigInt> {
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
        packed_slice_to_f64(self.width(), self.as_packed_bytes(), signed)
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
    pub(crate) fn slice(&self, total_bits: u32, lsb: u32, width: u32) -> SignalValueKind {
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

    pub(crate) fn format(&self, radix: ValueRadix, default_signed: bool) -> String {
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

    pub(crate) fn matches_bit_pattern(&self, pattern: &str) -> bool {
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
