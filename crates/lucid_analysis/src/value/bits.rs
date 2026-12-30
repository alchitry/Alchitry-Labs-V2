use num_bigint::{BigInt, Sign};
use num_traits::{One, Zero};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub enum Bit {
    B0,
    B1,
    Bx,
    Bz,
}

impl Bit {
    pub fn as_char(self) -> char {
        match self {
            Self::B0 => '0',
            Self::B1 => '1',
            Self::Bx => 'x',
            Self::Bz => 'z',
        }
    }

    pub fn invert(self) -> Self {
        match self {
            Self::B0 => Self::B1,
            Self::B1 => Self::B0,
            Self::Bx | Self::Bz => Self::Bx,
        }
    }

    pub fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::B0, _) | (_, Self::B0) => Self::B0,
            (Self::B1, Self::B1) => Self::B1,
            _ => Self::Bx,
        }
    }

    pub fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::B1, _) | (_, Self::B1) => Self::B1,
            (Self::B0, Self::B0) => Self::B0,
            _ => Self::Bx,
        }
    }

    pub fn xor(self, other: Self) -> Self {
        match (self, other) {
            (Self::B0, Self::B0) | (Self::B1, Self::B1) => Self::B0,
            (Self::B0, Self::B1) | (Self::B1, Self::B0) => Self::B1,
            _ => Self::Bx,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct BitList {
    pub bits: Vec<Bit>,
    pub signed: bool,
}

impl BitList {
    pub fn new(bits: Vec<Bit>, signed: bool) -> Self {
        Self { bits, signed }
    }

    pub fn width(&self) -> u32 {
        u32::try_from(self.bits.len()).unwrap_or(u32::MAX)
    }

    pub fn from_bigint(value: &BigInt, width: u32, signed: bool) -> Self {
        if width == 0 {
            return Self::new(Vec::new(), signed);
        }
        let bytes = value.to_signed_bytes_le();
        let sign_ext = if value.sign() == Sign::Minus {
            Bit::B1
        } else {
            Bit::B0
        };
        let width_usize = width as usize;
        let mut bits = Vec::with_capacity(width_usize);
        for index in 0..width_usize {
            let byte_idx = index / 8;
            let bit = if let Some(&byte) = bytes.get(byte_idx) {
                if (byte >> (index % 8)) & 1 != 0 {
                    Bit::B1
                } else {
                    Bit::B0
                }
            } else {
                sign_ext
            };
            bits.push(bit);
        }
        Self { bits, signed }
    }

    pub fn from_binary_digits(digits: &str, width: u32, signed: bool) -> Option<Self> {
        let clean: Vec<_> = digits.chars().filter(|ch| *ch != '_').collect();
        let mut bits = Vec::with_capacity(clean.len());
        for digit in clean.into_iter().rev() {
            bits.push(match digit {
                '0' => Bit::B0,
                '1' => Bit::B1,
                'x' | 'X' => Bit::Bx,
                'z' | 'Z' => Bit::Bz,
                _ => return None,
            });
        }
        Some(Self::fit(bits, width, signed))
    }

    pub fn from_hex_digits(digits: &str, width: u32, signed: bool) -> Option<Self> {
        let clean: Vec<_> = digits.chars().filter(|ch| *ch != '_').collect();
        let mut bits = Vec::with_capacity(clean.len().saturating_mul(4));
        for digit in clean.into_iter().rev() {
            match digit {
                'x' | 'X' => bits.extend([Bit::Bx; 4]),
                'z' | 'Z' => bits.extend([Bit::Bz; 4]),
                value => {
                    let nibble = value.to_digit(16)?;
                    bits.extend((0..4).map(|offset| {
                        if nibble & (1 << offset) == 0 {
                            Bit::B0
                        } else {
                            Bit::B1
                        }
                    }));
                }
            }
        }
        Some(Self::fit(bits, width, signed))
    }

    pub fn from_decimal_digits(digits: &str, width: u32, signed: bool) -> Option<Self> {
        let clean = digits.replace('_', "");
        if clean.chars().any(|ch| matches!(ch, 'x' | 'X' | 'z' | 'Z')) {
            return Some(Self::new(vec![Bit::Bx; width as usize], signed));
        }
        let value = BigInt::parse_bytes(clean.as_bytes(), 10)?;
        Some(Self::from_bigint(&value, width, signed))
    }

    pub fn minimum_bits(value: &BigInt) -> u32 {
        match value.sign() {
            Sign::Minus => {
                let complement = BigInt::from(-1) - value;
                u32::try_from(complement.bits().saturating_add(1)).unwrap_or(u32::MAX)
            }
            _ => u32::try_from(value.bits().max(1)).unwrap_or(u32::MAX),
        }
    }

    pub fn minimum_signed_bits(value: &BigInt) -> u32 {
        match value.sign() {
            Sign::NoSign => 1,
            Sign::Plus => u32::try_from(value.bits().saturating_add(1)).unwrap_or(u32::MAX),
            Sign::Minus => {
                let complement = BigInt::from(-1) - value;
                u32::try_from(complement.bits().saturating_add(1)).unwrap_or(u32::MAX)
            }
        }
    }

    pub fn to_bigint(&self, signed: bool) -> Option<BigInt> {
        if self
            .bits
            .iter()
            .any(|bit| !matches!(bit, Bit::B0 | Bit::B1))
        {
            return None;
        }
        let mut value = BigInt::zero();
        for (index, bit) in self.bits.iter().enumerate() {
            if *bit == Bit::B1 {
                value |= BigInt::one() << index;
            }
        }
        if signed && self.bits.last() == Some(&Bit::B1) {
            value -= BigInt::one() << self.bits.len();
        }
        Some(value)
    }

    pub fn resize(&self, width: u32) -> Self {
        let mut bits = self
            .bits
            .iter()
            .take(width as usize)
            .copied()
            .collect::<Vec<_>>();
        let extension = match self.bits.last().copied() {
            Some(Bit::Bx) => Bit::Bx,
            Some(Bit::Bz) => Bit::Bz,
            Some(Bit::B1) if self.signed => Bit::B1,
            _ => Bit::B0,
        };
        bits.resize(width as usize, extension);
        Self::new(bits, self.signed)
    }

    pub fn is_number(&self) -> bool {
        self.bits.iter().all(|bit| matches!(bit, Bit::B0 | Bit::B1))
    }

    fn fit(mut bits: Vec<Bit>, width: u32, signed: bool) -> Self {
        bits.truncate(width as usize);
        let extension = match bits.last().copied() {
            Some(Bit::Bx) => Bit::Bx,
            Some(Bit::Bz) => Bit::Bz,
            _ => Bit::B0,
        };
        bits.resize(width as usize, extension);
        Self { bits, signed }
    }
}
