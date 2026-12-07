use num_bigint::BigInt;

use super::{Bit, BitList, Value, Width};

impl Value {
    pub fn is_number(&self) -> bool {
        match self {
            Self::Bits(bits) => bits.is_number(),
            Self::Array(values) => values.iter().all(Self::is_number),
            Self::Struct(_, members) => members.iter().all(|(_, value)| value.is_number()),
            Self::Undefined(_) => false,
        }
    }

    pub fn to_bigint(&self, signed: bool) -> Option<BigInt> {
        match self {
            Self::Bits(bits) => bits.to_bigint(signed),
            _ => None,
        }
    }

    pub fn resize(&self, width: &Width) -> Option<Self> {
        match (self, width) {
            (Self::Bits(bits), Width::Bits(width)) => Some(Self::Bits(bits.resize(*width))),
            (Self::Array(values), Width::Array(size, element_width)) => {
                let resized = values
                    .iter()
                    .map(|value| value.resize(element_width))
                    .collect::<Option<Vec<_>>>()?;
                if resized.len() == *size as usize {
                    Some(Self::Array(resized))
                } else {
                    None
                }
            }
            (Self::Struct(id, _), Width::Struct(width_id)) if id == width_id => Some(self.clone()),
            (Self::Undefined(_), width) => Some(Self::Undefined(width.clone())),
            _ => None,
        }
    }

    pub fn bitwise_and(&self, other: &Self) -> Option<Self> {
        self.bitwise(other, Bit::and)
    }

    pub fn bitwise_or(&self, other: &Self) -> Option<Self> {
        self.bitwise(other, Bit::or)
    }

    pub fn bitwise_xor(&self, other: &Self) -> Option<Self> {
        self.bitwise(other, Bit::xor)
    }

    pub fn invert(&self) -> Option<Self> {
        match self {
            Self::Bits(bits) => Some(Self::Bits(BitList::new(
                bits.bits.iter().map(|bit| bit.invert()).collect(),
                bits.signed,
            ))),
            Self::Array(values) => Some(Self::Array(
                values
                    .iter()
                    .map(Self::invert)
                    .collect::<Option<Vec<_>>>()?,
            )),
            Self::Undefined(width) => Some(Self::Undefined(width.clone())),
            Self::Struct(_, _) => None,
        }
    }

    pub fn logical_truth(&self) -> Bit {
        match self {
            Self::Bits(bits) => truth_of_bits(&bits.bits),
            Self::Array(values) => {
                let truths = values.iter().map(Self::logical_truth).collect::<Vec<_>>();
                if truths.contains(&Bit::B1) {
                    Bit::B1
                } else if truths.iter().all(|truth| *truth == Bit::B0) {
                    Bit::B0
                } else {
                    Bit::Bx
                }
            }
            Self::Struct(_, _) => Bit::Bx,
            Self::Undefined(_) => Bit::Bx,
        }
    }

    pub fn reduce_and(&self) -> Option<Self> {
        self.reduce(|left, right| left.and(right), Bit::B1)
    }

    pub fn reduce_or(&self) -> Option<Self> {
        self.reduce(|left, right| left.or(right), Bit::B0)
    }

    pub fn reduce_xor(&self) -> Option<Self> {
        self.reduce(|left, right| left.xor(right), Bit::B0)
    }

    fn bitwise(&self, other: &Self, operation: fn(Bit, Bit) -> Bit) -> Option<Self> {
        match (self, other) {
            (Self::Bits(left), Self::Bits(right)) => {
                let width = left.width().max(right.width());
                let left = left.resize(width);
                let right = right.resize(width);
                Some(Self::Bits(BitList::new(
                    left.bits
                        .iter()
                        .zip(right.bits.iter())
                        .map(|(left, right)| operation(*left, *right))
                        .collect(),
                    left.signed && right.signed,
                )))
            }
            (Self::Array(left), Self::Array(right)) if left.len() == right.len() => {
                Some(Self::Array(
                    left.iter()
                        .zip(right)
                        .map(|(left, right)| left.bitwise(right, operation))
                        .collect::<Option<Vec<_>>>()?,
                ))
            }
            (Self::Undefined(width), other) | (other, Self::Undefined(width)) => Some(
                Self::Undefined(width.merge(&other.width()).unwrap_or(Width::Unknown)),
            ),
            _ => None,
        }
    }

    fn reduce(&self, operation: fn(Bit, Bit) -> Bit, initial: Bit) -> Option<Self> {
        fn fold_bits(bits: &[Bit], operation: fn(Bit, Bit) -> Bit, initial: Bit) -> Bit {
            bits.iter().copied().fold(initial, operation)
        }
        let value = match self {
            Self::Bits(bits) => fold_bits(&bits.bits, operation, initial),
            Self::Array(values) => {
                let mut result = initial;
                for value in values {
                    let reduced = value.reduce(operation, initial)?;
                    let Self::Bits(bits) = reduced else {
                        return None;
                    };
                    result = operation(result, bits.bits.first().copied().unwrap_or(initial));
                }
                result
            }
            Self::Undefined(_) => Bit::Bx,
            Self::Struct(_, _) => return None,
        };
        Some(Self::Bits(BitList::new(vec![value], false)))
    }
}

fn truth_of_bits(bits: &[Bit]) -> Bit {
    if bits.contains(&Bit::B1) {
        Bit::B1
    } else if bits.iter().all(|bit| *bit == Bit::B0) {
        Bit::B0
    } else {
        Bit::Bx
    }
}
