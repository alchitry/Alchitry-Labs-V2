mod bits;
mod ops;
mod width;

use num_bigint::BigInt;

pub use bits::{Bit, BitList};
pub use width::Width;

pub type StructTypeId = u32;

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct StructMember {
    pub name: String,
    pub width: Width,
    pub signed: bool,
    pub scalar: Option<crate::signature::HlsScalarType>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct StructType {
    pub id: StructTypeId,
    pub name: String,
    pub members: Vec<StructMember>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub enum Value {
    Bits(BitList),
    Array(Vec<Value>),
    Struct(StructTypeId, Vec<(String, Value)>),
    Undefined(Width),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, salsa::SalsaValue)]
pub enum Constness {
    Dynamic,
    Known,
    Fixed,
    Constant,
}

impl Constness {
    pub fn combine(self, other: Self) -> Self {
        self.min(other)
    }

    pub fn is_known(self) -> bool {
        self >= Self::Known
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct ExprInfo {
    pub value: Value,
    pub constness: Constness,
}

impl ExprInfo {
    pub fn new(value: Value, constness: Constness) -> Self {
        Self { value, constness }
    }

    pub fn poison() -> Self {
        Self::new(Value::Undefined(Width::Unknown), Constness::Fixed)
    }

    pub fn undefined(width: Width, constness: Constness) -> Self {
        Self::new(Value::Undefined(width), constness)
    }

    pub fn width(&self) -> Width {
        self.value.width()
    }

    pub fn is_poisoned(&self) -> bool {
        matches!(self.value, Value::Undefined(Width::Unknown))
    }
}

impl Value {
    pub fn width(&self) -> Width {
        match self {
            Self::Bits(bits) => Width::Bits(bits.width()),
            Self::Array(values) => {
                let Some(first) = values.first() else {
                    return Width::Array(0, Box::new(Width::Unknown));
                };
                let element_width = first.width();
                if values
                    .iter()
                    .skip(1)
                    .any(|value| !element_width.is_compatible_with(&value.width()))
                {
                    return Width::Unknown;
                }
                Width::Array(
                    u32::try_from(values.len()).unwrap_or(u32::MAX),
                    Box::new(element_width),
                )
            }
            Self::Struct(id, _) => Width::Struct(*id),
            Self::Undefined(width) => width.clone(),
        }
    }

    pub fn as_bigint(&self, signed: bool) -> Option<BigInt> {
        match self {
            Self::Bits(bits) => bits.to_bigint(signed),
            _ => None,
        }
    }

    pub fn integer(&self) -> Option<BigInt> {
        match self {
            Self::Bits(bits) => bits.to_bigint(bits.signed),
            _ => None,
        }
    }
}
