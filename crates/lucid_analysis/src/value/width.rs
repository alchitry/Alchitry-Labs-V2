use super::StructTypeId;

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub enum Width {
    Bits(u32),
    Array(u32, Box<Width>),
    Struct(StructTypeId),
    UnknownBits,
    UnknownArray(Box<Width>),
    Unknown,
}

impl Width {
    pub fn is_simple(&self) -> bool {
        matches!(self, Self::Bits(_) | Self::UnknownBits)
    }

    pub fn is_array(&self) -> bool {
        matches!(self, Self::Array(_, _) | Self::UnknownArray(_))
    }

    pub fn is_unknown(&self) -> bool {
        match self {
            Self::Unknown | Self::UnknownBits => true,
            Self::UnknownArray(_) => true,
            Self::Array(_, element) => element.is_unknown(),
            Self::Bits(_) | Self::Struct(_) => false,
        }
    }

    pub fn bit_count(&self) -> Option<u64> {
        match self {
            Self::Bits(width) => Some(u64::from(*width)),
            Self::Array(size, element) => element
                .bit_count()
                .and_then(|element_bits| element_bits.checked_mul(u64::from(*size))),
            Self::Struct(_) | Self::UnknownBits | Self::UnknownArray(_) | Self::Unknown => None,
        }
    }

    pub fn is_compatible_with(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Unknown, _) | (_, Self::Unknown) => true,
            (Self::Bits(_), Self::Bits(_))
            | (Self::Bits(_), Self::UnknownBits)
            | (Self::UnknownBits, Self::Bits(_))
            | (Self::UnknownBits, Self::UnknownBits) => true,
            (Self::Array(size, element), Self::Array(other_size, other_element)) => {
                size == other_size && element.is_compatible_with(other_element)
            }
            (Self::Array(_, element), Self::UnknownArray(other_element))
            | (Self::UnknownArray(element), Self::Array(_, other_element))
            | (Self::UnknownArray(element), Self::UnknownArray(other_element)) => {
                element.is_compatible_with(other_element)
            }
            (Self::Struct(id), Self::Struct(other_id)) => id == other_id,
            _ => false,
        }
    }

    pub fn can_assign(&self, source: &Self) -> bool {
        if self.is_simple() && source.is_simple() {
            return true;
        }
        match (self, source) {
            (Self::Unknown, _) | (_, Self::Unknown) => true,
            (Self::Bits(target), Self::Bits(source)) => target == source,
            (Self::Bits(_), Self::UnknownBits)
            | (Self::UnknownBits, Self::Bits(_) | Self::UnknownBits) => true,
            (Self::Array(size, element), Self::Array(source_size, source_element)) => {
                size == source_size && element.can_assign_nested(source_element)
            }
            (Self::Array(_, element), Self::UnknownArray(source_element))
            | (Self::UnknownArray(element), Self::Array(_, source_element))
            | (Self::UnknownArray(element), Self::UnknownArray(source_element)) => {
                element.can_assign_nested(source_element)
            }
            (Self::Struct(id), Self::Struct(source_id)) => id == source_id,
            _ => false,
        }
    }

    fn can_assign_nested(&self, source: &Self) -> bool {
        match (self, source) {
            (Self::Unknown, _) | (_, Self::Unknown) => true,
            (Self::Bits(target), Self::Bits(source)) => target == source,
            (Self::Bits(_), Self::UnknownBits)
            | (Self::UnknownBits, Self::Bits(_) | Self::UnknownBits) => true,
            (Self::Array(size, element), Self::Array(source_size, source_element)) => {
                size == source_size && element.can_assign_nested(source_element)
            }
            (Self::Array(_, element), Self::UnknownArray(source_element))
            | (Self::UnknownArray(element), Self::Array(_, source_element))
            | (Self::UnknownArray(element), Self::UnknownArray(source_element)) => {
                element.can_assign_nested(source_element)
            }
            (Self::Struct(id), Self::Struct(source_id)) => id == source_id,
            _ => false,
        }
    }

    pub fn will_truncate(&self, source: &Self) -> bool {
        match (self, source) {
            (Self::Bits(target), Self::Bits(source)) => target < source,
            (Self::Array(_, target), Self::Array(_, source)) => target.will_truncate(source),
            (Self::Array(_, target), Self::UnknownArray(source))
            | (Self::UnknownArray(target), Self::Array(_, source))
            | (Self::UnknownArray(target), Self::UnknownArray(source)) => {
                target.will_truncate(source)
            }
            _ => false,
        }
    }

    pub fn merge(&self, other: &Self) -> Option<Self> {
        if !self.is_compatible_with(other) {
            return None;
        }
        match (self, other) {
            (Self::Unknown, width) | (width, Self::Unknown) => Some(width.clone()),
            (Self::Bits(width), Self::Bits(other_width)) => {
                Some(Self::Bits((*width).max(*other_width)))
            }
            (Self::Bits(width), Self::UnknownBits) | (Self::UnknownBits, Self::Bits(width)) => {
                Some(Self::Bits(*width))
            }
            (Self::UnknownBits, Self::UnknownBits) => Some(Self::UnknownBits),
            (Self::Array(size, element), Self::Array(_, other_element)) => {
                Some(Self::Array(*size, Box::new(element.merge(other_element)?)))
            }
            (Self::Array(size, element), Self::UnknownArray(other_element))
            | (Self::UnknownArray(element), Self::Array(size, other_element)) => {
                Some(Self::Array(*size, Box::new(element.merge(other_element)?)))
            }
            (Self::UnknownArray(element), Self::UnknownArray(other_element)) => {
                Some(Self::UnknownArray(Box::new(element.merge(other_element)?)))
            }
            (Self::Struct(id), Self::Struct(_)) => Some(Self::Struct(*id)),
            _ => None,
        }
    }

    pub fn array_element(&self) -> Option<&Self> {
        match self {
            Self::Array(_, element) | Self::UnknownArray(element) => Some(element),
            _ => None,
        }
    }

    pub fn array_size(&self) -> Option<u32> {
        match self {
            Self::Array(size, _) => Some(*size),
            Self::UnknownArray(_)
            | Self::Unknown
            | Self::Bits(_)
            | Self::UnknownBits
            | Self::Struct(_) => None,
        }
    }

    pub fn select_bits(&self, width: u32) -> Option<Self> {
        if self.is_simple() {
            Some(Self::Bits(width))
        } else {
            None
        }
    }

    pub fn format_with<F>(&self, struct_name: &F) -> String
    where
        F: Fn(u32) -> Option<String>,
    {
        let mut out = String::new();
        let mut current = self;
        loop {
            match current {
                Self::Bits(bits) => {
                    out.push_str(&format!("[{bits}]"));
                    return out;
                }
                Self::Array(size, element) => {
                    out.push_str(&format!("[{size}]"));
                    current = element;
                }
                Self::Struct(id) => {
                    if let Some(name) = struct_name(*id) {
                        out.push_str(&format!("<{name}>"));
                    } else {
                        out.push_str("<struct>");
                    }
                    return out;
                }
                Self::UnknownBits => {
                    out.push_str("[?]");
                    return out;
                }
                Self::UnknownArray(element) => {
                    out.push_str("[?]");
                    current = element;
                }
                Self::Unknown => {
                    if out.is_empty() {
                        out.push_str("<unknown>");
                    } else {
                        out.push_str("[?]");
                    }
                    return out;
                }
            }
        }
    }
}

impl std::fmt::Display for Width {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.format_with(&|_| None))
    }
}
