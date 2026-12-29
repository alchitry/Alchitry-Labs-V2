//! Number radix, fixed-point formatting/parsing, and field state for Register Interface.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Radix {
    #[default]
    Decimal,
    Hex,
    Binary,
}

impl Radix {
    pub(crate) const ALL: [Self; 3] = [Self::Decimal, Self::Hex, Self::Binary];

    pub(crate) const fn base(self) -> u32 {
        match self {
            Self::Decimal => 10,
            Self::Hex => 16,
            Self::Binary => 2,
        }
    }

    pub(crate) const fn prefix(self) -> &'static str {
        match self {
            Self::Decimal => "d",
            Self::Hex => "h",
            Self::Binary => "b",
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Decimal => "Decimal",
            Self::Hex => "Hex",
            Self::Binary => "Binary",
        }
    }
}

pub(crate) const MAX_FRACTIONAL_BITS: u32 = 31;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NumberFieldState {
    pub(crate) value: i32,
    pub(crate) fractional_bits: u32,
    pub(crate) signed: bool,
    pub(crate) radix: Radix,
    pub(crate) text: String,
    pub(crate) valid: bool,
}

impl NumberFieldState {
    #[cfg(test)]
    pub(crate) fn new(value: i32, fractional_bits: u32, signed: bool, radix: Radix) -> Self {
        let fractional_bits = fractional_bits.min(MAX_FRACTIONAL_BITS);
        let text = format_value(value, fractional_bits, signed, radix, false);
        Self {
            value,
            fractional_bits,
            signed,
            radix,
            text,
            valid: true,
        }
    }

    /// Creates an empty field with no parsed value (`valid == false`) so an
    /// input's placeholder text is visible by default.
    pub(crate) fn empty(fractional_bits: u32, signed: bool, radix: Radix) -> Self {
        Self {
            value: 0,
            fractional_bits: fractional_bits.min(MAX_FRACTIONAL_BITS),
            signed,
            radix,
            text: String::new(),
            valid: false,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }

    pub(crate) fn is_invalid_non_empty(&self) -> bool {
        !self.valid && !self.is_empty()
    }

    pub(crate) fn with_new_value(&self, value: i32) -> Self {
        Self {
            value,
            fractional_bits: self.fractional_bits,
            signed: self.signed,
            radix: self.radix,
            text: format_value(value, self.fractional_bits, self.signed, self.radix, false),
            valid: true,
        }
    }

    pub(crate) fn set_text(&mut self, text: String) {
        let normalized = text.to_uppercase();
        match parse_value(&normalized, self.fractional_bits, self.radix, self.signed) {
            Some(value) => {
                self.value = value;
                self.text = normalized;
                self.valid = true;
            }
            None => {
                self.text = normalized;
                self.valid = false;
            }
        }
    }

    pub(crate) fn reformat(&mut self) {
        if let Some(value) = parse_value(&self.text, self.fractional_bits, self.radix, self.signed)
        {
            self.value = value;
            self.text = format_value(value, self.fractional_bits, self.signed, self.radix, false);
            self.valid = true;
        }
    }

    pub(crate) fn set_radix(&mut self, radix: Radix) {
        self.radix = radix;
        if self.valid {
            self.text = format_value(
                self.value,
                self.fractional_bits,
                self.signed,
                self.radix,
                false,
            );
        } else {
            let text = self.text.clone();
            self.set_text(text);
        }
    }

    pub(crate) fn set_signed(&mut self, signed: bool) {
        self.signed = signed;
        if self.valid {
            self.text = format_value(
                self.value,
                self.fractional_bits,
                self.signed,
                self.radix,
                false,
            );
        } else {
            let text = self.text.clone();
            self.set_text(text);
        }
    }

    pub(crate) fn set_fractional_bits(&mut self, bits: u32) {
        self.fractional_bits = bits.min(MAX_FRACTIONAL_BITS);
        if self.valid {
            // Reinterpret the underlying bit pattern with the new fractional bit count.
            self.text = format_value(
                self.value,
                self.fractional_bits,
                self.signed,
                self.radix,
                false,
            );
        } else {
            self.reformat();
        }
    }

    /// Flips bit `bit` (`0..32`) of the underlying 32-bit value, updates the formatted
    /// text to match the current radix/signedness/fractional-bit configuration, and
    /// returns the updated raw `i32` value.
    pub(crate) fn toggle_bit(&mut self, bit: u32) -> i32 {
        if bit < 32 {
            let next = ((self.value as u32) ^ (1u32 << bit)) as i32;
            *self = self.with_new_value(next);
        }
        self.value
    }
}

pub(crate) fn raw_to_f64(value: i32, fractional_bits: u32, signed: bool) -> f64 {
    let raw = if signed {
        f64::from(value)
    } else {
        f64::from(value as u32)
    };
    if fractional_bits == 0 {
        raw
    } else {
        raw / 2.0_f64.powi(fractional_bits as i32)
    }
}

fn format_unsigned_radix(mut value: u64, base: u32) -> String {
    if value == 0 {
        return "0".to_owned();
    }
    let mut digits = Vec::new();
    let base = u64::from(base);
    while value > 0 {
        let rem = (value % base) as u8;
        let ch = if rem < 10 {
            (b'0' + rem) as char
        } else {
            (b'A' + (rem - 10)) as char
        };
        digits.push(ch);
        value /= base;
    }
    digits.into_iter().rev().collect()
}

fn format_signed_radix(value: i64, base: u32) -> String {
    if value < 0 {
        format!("-{}", format_unsigned_radix(value.unsigned_abs(), base))
    } else {
        format_unsigned_radix(value as u64, base)
    }
}

fn format_fixed_point(value: i64, fractional_bits: u32, base: u32) -> String {
    let mut out = String::new();
    let abs_val = if value < 0 {
        out.push('-');
        value.unsigned_abs()
    } else {
        value as u64
    };
    let fractional_mask = (1u64 << fractional_bits) - 1;
    out.push_str(&format_unsigned_radix(abs_val >> fractional_bits, base));
    out.push('.');
    let mut fraction = abs_val & fractional_mask;
    let bits_per_digit = match base {
        2 => 1,
        16 => 4,
        _ => 0,
    };
    if bits_per_digit != 0 {
        let digits = fractional_bits.div_ceil(bits_per_digit);
        for _ in 0..digits {
            fraction *= u64::from(base);
            let digit = fraction >> fractional_bits;
            out.push_str(&format_unsigned_radix(digit, base));
            fraction &= fractional_mask;
        }
    } else if fraction == 0 {
        out.push('0');
    } else {
        let mut guard = 0;
        while fraction != 0 && guard < 36 {
            guard += 1;
            fraction *= u64::from(base);
            let digit = fraction >> fractional_bits;
            out.push_str(&format_unsigned_radix(digit, base));
            fraction &= fractional_mask;
        }
    }
    out
}

pub(crate) fn format_value(
    value: i32,
    fractional_bits: u32,
    signed: bool,
    radix: Radix,
    include_prefix: bool,
) -> String {
    let fractional_bits = fractional_bits.min(MAX_FRACTIONAL_BITS);
    let mut out = String::new();
    if include_prefix {
        out.push_str(radix.prefix());
    }
    let base = radix.base();
    if fractional_bits != 0 {
        let widened = if signed {
            i64::from(value)
        } else {
            i64::from(value as u32)
        };
        out.push_str(&format_fixed_point(widened, fractional_bits, base));
    } else if signed {
        out.push_str(&format_signed_radix(i64::from(value), base));
    } else {
        out.push_str(&format_unsigned_radix(u64::from(value as u32), base));
    }
    out
}

pub(crate) fn parse_value(
    text: &str,
    fractional_bits: u32,
    radix: Radix,
    signed: bool,
) -> Option<i32> {
    let fractional_bits = fractional_bits.min(MAX_FRACTIONAL_BITS);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if fractional_bits == 0 {
        if signed {
            i32::from_str_radix(trimmed, radix.base()).ok()
        } else {
            u32::from_str_radix(trimmed, radix.base())
                .ok()
                .map(|v| v as i32)
        }
    } else {
        parse_fixed_point(trimmed, fractional_bits, radix.base(), signed)
    }
}

fn parse_fixed_point(text: &str, fractional_bits: u32, base: u32, signed: bool) -> Option<i32> {
    let mut body = text.trim();
    if body.is_empty() {
        return None;
    }
    let mut negative = false;
    if let Some(rest) = body.strip_prefix('-') {
        if !signed {
            return None;
        }
        negative = true;
        body = rest;
    } else if let Some(rest) = body.strip_prefix('+') {
        body = rest;
    }

    let mut parts = body.split('.');
    let int_part = parts.next().unwrap_or_default();
    let frac_part = parts.next().unwrap_or_default();
    if parts.next().is_some() || (int_part.is_empty() && frac_part.is_empty()) {
        return None;
    }

    let int_value = if int_part.is_empty() {
        0u128
    } else {
        u128::from_str_radix(int_part, base).ok()?
    };

    let mut frac_value = 0u128;
    if !frac_part.is_empty() {
        // Validate every digit first so invalid trailing digits are always rejected.
        for ch in frac_part.chars() {
            ch.to_digit(base)?;
        }
        // Keep enough fractional digits for exact rounding with fractional_bits <= 31
        // while staying safely below u128::MAX after shifting left by 31 bits.
        let max_digits = match base {
            2 => 64,
            16 => 20,
            _ => 25,
        };
        let base_u128 = u128::from(base);
        let mut numerator = 0u128;
        let mut denominator = 1u128;
        for ch in frac_part.chars().take(max_digits) {
            let digit = u128::from(ch.to_digit(base)?);
            numerator = numerator.checked_mul(base_u128)?.checked_add(digit)?;
            denominator = denominator.checked_mul(base_u128)?;
        }
        frac_value = ((numerator << fractional_bits) + (denominator >> 1)) / denominator;
    }

    let magnitude = int_value
        .checked_shl(fractional_bits)?
        .checked_add(frac_value)?;
    if signed {
        let value = if negative {
            -(i128::try_from(magnitude).ok()?)
        } else {
            i128::try_from(magnitude).ok()?
        };
        i32::try_from(value).ok()
    } else {
        u32::try_from(magnitude).ok().map(|v| v as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::{NumberFieldState, Radix, format_value, parse_value, raw_to_f64};

    #[test]
    fn formats_and_parses_integer_radices() {
        assert_eq!(format_value(255, 0, false, Radix::Decimal, false), "255");
        assert_eq!(format_value(255, 0, false, Radix::Hex, true), "hFF");
        assert_eq!(format_value(10, 0, false, Radix::Binary, true), "b1010");
        assert_eq!(format_value(-1, 0, false, Radix::Hex, false), "FFFFFFFF");
        assert_eq!(format_value(-1, 0, true, Radix::Decimal, false), "-1");
        assert_eq!(format_value(-16, 0, true, Radix::Hex, false), "-10");

        assert_eq!(parse_value("FF", 0, Radix::Hex, false), Some(255));
        assert_eq!(parse_value("FFFFFFFF", 0, Radix::Hex, false), Some(-1));
        assert_eq!(parse_value("-42", 0, Radix::Decimal, true), Some(-42));
        assert_eq!(parse_value("-42", 0, Radix::Decimal, false), None);
        assert_eq!(parse_value("10110", 0, Radix::Binary, false), Some(22));
    }

    #[test]
    fn formats_and_parses_fixed_point_values() {
        // 3.5 with 4 fractional bits = 56
        assert_eq!(format_value(56, 4, false, Radix::Decimal, false), "3.5");
        assert_eq!(format_value(56, 4, false, Radix::Hex, false), "3.8");
        assert_eq!(format_value(56, 4, false, Radix::Binary, false), "11.1000");

        assert_eq!(parse_value("3.5", 4, Radix::Decimal, false), Some(56));
        assert_eq!(parse_value("3.8", 4, Radix::Hex, false), Some(56));
        assert_eq!(parse_value("-1.25", 4, Radix::Decimal, true), Some(-20));
        assert_eq!(format_value(-20, 4, true, Radix::Decimal, false), "-1.25");
        assert_eq!(parse_value("-1.25", 4, Radix::Decimal, false), None);

        // Rounding to nearest fixed-point step (1/4 = 0.25): 0.37 -> 0.25 (1), 0.38 -> 0.5 (2)
        assert_eq!(parse_value("0.37", 2, Radix::Decimal, false), Some(1));
        assert_eq!(parse_value("0.38", 2, Radix::Decimal, false), Some(2));
        assert!((raw_to_f64(56, 4, false) - 3.5).abs() < 1e-12);
        assert!((raw_to_f64(-20, 4, true) - -1.25).abs() < 1e-12);
    }

    #[test]
    fn state_transitions_preserve_underlying_value() {
        let mut field = NumberFieldState::new(0x1A, 0, false, Radix::Decimal);
        assert_eq!(field.text, "26");
        field.set_radix(Radix::Hex);
        assert_eq!(field.text, "1A");
        field.set_fractional_bits(1);
        // 0x1A = 26 -> 13.0 -> hex D.0
        assert_eq!(field.text, "D.0");
        field.set_radix(Radix::Decimal);
        assert_eq!(field.text, "13.0");
    }

    #[test]
    fn parse_and_format_handle_integer_boundaries_and_overflow() {
        assert_eq!(
            parse_value(&i32::MIN.to_string(), 0, Radix::Decimal, true),
            Some(i32::MIN)
        );
        assert_eq!(
            parse_value(&i32::MAX.to_string(), 0, Radix::Decimal, true),
            Some(i32::MAX)
        );
        assert_eq!(
            parse_value(&u32::MAX.to_string(), 0, Radix::Decimal, false),
            Some(-1)
        );
        assert_eq!(parse_value("2147483648", 0, Radix::Decimal, true), None);
        assert_eq!(parse_value("-2147483649", 0, Radix::Decimal, true), None);
        assert_eq!(parse_value("4294967296", 0, Radix::Decimal, false), None);

        // Fixed-point overflow and malformed inputs.
        assert_eq!(parse_value("1.2.3", 4, Radix::Decimal, false), None);
        assert_eq!(parse_value(".", 4, Radix::Decimal, false), None);
        assert_eq!(parse_value("1.2G", 4, Radix::Hex, false), None);
        assert_eq!(parse_value("999999999.0", 4, Radix::Decimal, true), None);
        assert_eq!(parse_value("", 4, Radix::Decimal, true), None);
    }

    #[test]
    fn fractional_bits_clamps_and_invalid_state_recovers_on_mode_changes() {
        let mut field = NumberFieldState::new(1, 99, true, Radix::Decimal);
        assert_eq!(field.fractional_bits, super::MAX_FRACTIONAL_BITS);
        field.set_fractional_bits(128);
        assert_eq!(field.fractional_bits, super::MAX_FRACTIONAL_BITS);

        // Typing hex while in Decimal marks invalid; switching radix to Hex re-parses and recovers.
        let mut state = NumberFieldState::new(0, 0, false, Radix::Decimal);
        state.set_text("ff".to_owned());
        assert!(!state.valid);
        assert_eq!(state.text, "FF");

        state.set_radix(Radix::Hex);
        assert!(state.valid);
        assert_eq!(state.value, 0xFF);

        // Typing a negative value while unsigned marks invalid; toggling signed recovers.
        state.set_radix(Radix::Decimal);
        state.set_text("-10".to_owned());
        assert!(!state.valid);
        state.set_signed(true);
        assert!(state.valid);
        assert_eq!(state.value, -10);

        // Invalid fixed-point text recovers when fractional bits allow it.
        state.set_text("1.5".to_owned());
        assert!(!state.valid);
        state.set_fractional_bits(2);
        assert!(state.valid);
        assert_eq!(state.value, 6);
        assert_eq!(state.text, "1.5");
    }

    #[test]
    fn toggle_bit_updates_value_and_text_across_radices_signed_and_fixed_point() {
        // Unsigned Hex
        let mut hex = NumberFieldState::new(0, 0, false, Radix::Hex);
        assert_eq!(hex.toggle_bit(0), 1);
        assert_eq!(hex.text, "1");
        assert_eq!(hex.toggle_bit(31), i32::MIN + 1);
        assert_eq!(hex.text, "80000001");
        assert_eq!(hex.toggle_bit(31), 1);
        assert_eq!(hex.text, "1");

        // Signed Decimal (MSB flips sign to i32::MIN)
        let mut signed_dec = NumberFieldState::new(0, 0, true, Radix::Decimal);
        assert_eq!(signed_dec.toggle_bit(31), i32::MIN);
        assert_eq!(signed_dec.text, "-2147483648");
        assert_eq!(signed_dec.toggle_bit(0), i32::MIN + 1);
        assert_eq!(signed_dec.text, "-2147483647");
        assert_eq!(signed_dec.toggle_bit(31), 1);
        assert_eq!(signed_dec.text, "1");

        // Unsigned Binary
        let mut bin = NumberFieldState::new(0b1010, 0, false, Radix::Binary);
        assert_eq!(bin.toggle_bit(0), 0b1011);
        assert_eq!(bin.text, "1011");
        assert_eq!(bin.toggle_bit(3), 0b0011);
        assert_eq!(bin.text, "11");

        // Fixed-point (4 fractional bits: 1 LSB = 1/16 = 0.0625; bit 4 = 1.0)
        let mut fixed = NumberFieldState::new(0, 4, true, Radix::Decimal);
        assert_eq!(fixed.toggle_bit(3), 8); // +0.5
        assert_eq!(fixed.text, "0.5");
        assert_eq!(fixed.toggle_bit(4), 24); // +1.0 => 1.5
        assert_eq!(fixed.text, "1.5");
        assert_eq!(fixed.toggle_bit(3), 16); // -0.5 => 1.0
        assert_eq!(fixed.text, "1.0");

        // Out-of-range bit index is ignored safely; toggling also recovers from invalid text.
        let mut invalid = NumberFieldState::new(0x04, 0, false, Radix::Decimal);
        invalid.set_text("bad".to_owned());
        assert!(!invalid.valid);
        assert_eq!(invalid.toggle_bit(32), 0x04);
        assert!(!invalid.valid);
        assert_eq!(invalid.toggle_bit(0), 0x05);
        assert!(invalid.valid);
        assert_eq!(invalid.text, "5");
    }

    #[test]
    fn empty_field_is_not_invalid_and_stays_empty_across_radix_switches() {
        let mut field = NumberFieldState::empty(0, false, Radix::Decimal);
        assert!(field.is_empty());
        assert!(!field.valid);
        assert!(!field.is_invalid_non_empty());

        field.set_radix(Radix::Hex);
        assert!(field.is_empty());
        assert!(!field.valid);
        assert!(!field.is_invalid_non_empty());

        field.set_text("xyz".to_owned());
        assert!(!field.valid);
        assert!(field.is_invalid_non_empty());

        field.set_text("1a".to_owned());
        assert!(field.valid);
        assert_eq!(field.value, 0x1A);
        assert!(!field.is_invalid_non_empty());

        field.set_text(String::new());
        assert!(field.is_empty());
        assert!(!field.valid);
        assert!(!field.is_invalid_non_empty());
    }
}
