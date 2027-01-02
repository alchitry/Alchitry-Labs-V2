use std::path::PathBuf;

use alchitry_boards::{FpgaFamily, IoStandard};
use alchitry_diagnostics::FileId;
use text_size::TextRange;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConstraintFormat {
    Acf,
    Xdc,
    Pcf,
    Sdc,
}

impl ConstraintFormat {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Acf => "ACF",
            Self::Xdc => "XDC",
            Self::Pcf => "PCF",
            Self::Sdc => "SDC",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Acf => "acf",
            Self::Xdc => "xdc",
            Self::Pcf => "pcf",
            Self::Sdc => "sdc",
        }
    }

    pub const fn supports_family(self, family: FpgaFamily) -> bool {
        match self {
            Self::Acf => true,
            Self::Xdc => matches!(family, FpgaFamily::Artix7),
            Self::Pcf | Self::Sdc => matches!(family, FpgaFamily::Ice40),
        }
    }

    pub const fn supports_pin_constraints(self) -> bool {
        matches!(self, Self::Acf | Self::Xdc | Self::Pcf)
    }

    pub const fn supported_vendor(self) -> Option<&'static str> {
        match self {
            Self::Acf => None,
            Self::Xdc => Some("Xilinx"),
            Self::Pcf | Self::Sdc => Some("Lattice"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConstraintFile {
    pub file: FileId,
    pub path: PathBuf,
    pub text: String,
    pub library: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConstraintSet {
    pub pins: Vec<PinConstraint>,
    pub clock_groups: Vec<ClockGroupConstraint>,
    pub native: Vec<NativeBlock>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located<T> {
    pub value: T,
    pub file: FileId,
    pub range: TextRange,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinPull {
    Up,
    Down,
    Keep,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClockEdge {
    #[default]
    Rising,
    Falling,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IoDelayConstraint {
    pub clock: String,
    /// Minimum delay in picoseconds (`-min` in XDC/SDC). May be negative (e.g. hold requirements).
    pub min_ps: Option<i64>,
    /// Maximum delay in picoseconds (`-max` in XDC/SDC).
    pub max_ps: Option<i64>,
    pub edge: ClockEdge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockGroupKind {
    Asynchronous,
    LogicallyExclusive,
    PhysicallyExclusive,
}

impl ClockGroupKind {
    pub const fn sdc_flag(self) -> &'static str {
        match self {
            Self::Asynchronous => "-asynchronous",
            Self::LogicallyExclusive => "-logically_exclusive",
            Self::PhysicallyExclusive => "-physically_exclusive",
        }
    }

    pub const fn acf_keyword(self) -> &'static str {
        match self {
            Self::Asynchronous => "async",
            Self::LogicallyExclusive => "exclusive",
            Self::PhysicallyExclusive => "physically_exclusive",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockGroupConstraint {
    pub kind: ClockGroupKind,
    pub groups: Vec<Vec<String>>,
    pub file: FileId,
    pub range: TextRange,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PinAttributes {
    pub standard: Option<Located<String>>,
    pub pull: Option<Located<PinPull>>,
    pub drive: Option<Located<i32>>,
    pub slew: Option<Located<String>>,
    pub frequency_hz: Option<Located<u64>>,
    pub diff_term: Option<Located<bool>>,
    pub untimed: Option<Located<bool>>,
    pub input_delay: Option<Located<IoDelayConstraint>>,
    pub output_delay: Option<Located<IoDelayConstraint>>,
}

impl PinAttributes {
    pub fn standard_info<'a>(&self, standards: &'a [IoStandard]) -> Option<&'a IoStandard> {
        let name = &self.standard.as_ref()?.value;
        standards.iter().find(|standard| standard.name == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinConstraint {
    pub port: PortPath,
    pub resolved_port: Option<String>,
    pub pin: String,
    pub fpga_pin: Option<String>,
    pub bank: Option<u16>,
    pub attributes: PinAttributes,
    pub file: FileId,
    pub range: TextRange,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeBlock {
    pub text: String,
    pub file: FileId,
    pub range: TextRange,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selector {
    Index(u32),
    Member(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortPath {
    pub name: String,
    pub selectors: Vec<Selector>,
}

impl std::fmt::Display for PortPath {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.name)?;
        for selector in &self.selectors {
            match selector {
                Selector::Index(index) => write!(formatter, "[{index}]")?,
                Selector::Member(member) => write!(formatter, ".{member}")?,
            }
        }
        Ok(())
    }
}

/// Native SystemVerilog port shape preserving packed vs. unpacked dimensions,
/// exact `[left:right]` bounds (ascending or descending), and packed struct members.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativePortType {
    /// Scalar (`range: None`) or packed vector (`range: Some((left, right))`).
    Bits {
        width: u32,
        range: Option<(i64, i64)>,
    },
    /// Packed or unpacked array dimension with declared `[left:right]` bounds.
    Array {
        left: i64,
        right: i64,
        packed: bool,
        element: Box<NativePortType>,
    },
    /// Packed struct whose members are listed MSB-first.
    Struct(Vec<(String, NativePortType)>),
    Unknown,
}

impl NativePortType {
    pub fn bit_count(&self) -> Option<u64> {
        match self {
            Self::Bits { width, .. } => Some(u64::from(*width)),
            Self::Array {
                left,
                right,
                element,
                ..
            } => {
                let len = left.abs_diff(*right).checked_add(1)?;
                len.checked_mul(element.bit_count()?)
            }
            Self::Struct(members) => members.iter().try_fold(0u64, |total, (_, member)| {
                total.checked_add(member.bit_count()?)
            }),
            Self::Unknown => None,
        }
    }

    pub fn has_unpacked(&self) -> bool {
        match self {
            Self::Array {
                packed, element, ..
            } => !*packed || element.has_unpacked(),
            Self::Bits { .. } | Self::Struct(_) | Self::Unknown => false,
        }
    }

    pub fn contains_index(left: i64, right: i64, index: u32) -> bool {
        let idx = i64::from(index);
        idx >= left.min(right) && idx <= left.max(right)
    }

    pub fn to_port_type(&self) -> PortType {
        match self {
            Self::Bits { width, .. } => PortType::Bits(*width),
            Self::Array {
                left,
                right,
                element,
                ..
            } => match left
                .abs_diff(*right)
                .checked_add(1)
                .and_then(|len| u32::try_from(len).ok())
            {
                Some(size) => PortType::Array(size, Box::new(element.to_port_type())),
                None => PortType::Unknown,
            },
            Self::Struct(members) => PortType::Struct(
                members
                    .iter()
                    .map(|(name, ty)| (name.clone(), ty.to_port_type()))
                    .collect(),
            ),
            Self::Unknown => PortType::Unknown,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortType {
    Bits(u32),
    Array(u32, Box<PortType>),
    Struct(Vec<(String, PortType)>),
    Unknown,
}

impl PortType {
    pub fn bit_count(&self) -> Option<u64> {
        match self {
            Self::Bits(width) => Some(u64::from(*width)),
            Self::Array(size, element) => u64::from(*size).checked_mul(element.bit_count()?),
            Self::Struct(members) => members.iter().try_fold(0u64, |total, (_, member)| {
                total.checked_add(member.bit_count()?)
            }),
            Self::Unknown => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortDirection {
    Input,
    Output,
    InOut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopPort {
    pub name: String,
    pub direction: PortDirection,
    pub width: PortType,
    /// When `Some`, the top module is native SystemVerilog and uses declared
    /// SV array dimensions, `[left:right]` bounds, and packed struct layout
    /// instead of Lucid's 1D flattened top-port export convention.
    pub sv_shape: Option<NativePortType>,
    pub file: FileId,
    pub range: TextRange,
}

impl TopPort {
    /// Expands all 1-bit leaf ACF port paths up to `limit` bits, honoring
    /// native SystemVerilog `[left:right]` bounds when `sv_shape` is present.
    pub fn leaf_paths(&self, limit: u64) -> Option<Vec<String>> {
        if let Some(shape) = &self.sv_shape {
            let count = shape.bit_count()?;
            if count > limit {
                return None;
            }
            if count == 1 && !matches!(shape, NativePortType::Array { .. }) {
                if let NativePortType::Bits {
                    range: Some((left, right)),
                    ..
                } = shape
                    && left == right
                    && *left != 0
                {
                    return Some(vec![format!("{}[{left}]", self.name)]);
                }
                return Some(vec![self.name.clone()]);
            }
            let mut paths = Vec::with_capacity(count as usize);
            collect_native_sv_leaf_paths(&self.name, shape, &mut paths);
            return Some(paths);
        }
        let count = self.width.bit_count()?;
        if count > limit {
            return None;
        }
        if count == 1 {
            return Some(vec![self.name.clone()]);
        }
        let mut paths = Vec::with_capacity(count as usize);
        collect_port_type_leaf_paths(&self.name, &self.width, &mut paths);
        Some(paths)
    }
}

fn collect_port_type_leaf_paths(prefix: &str, ty: &PortType, output: &mut Vec<String>) {
    match ty {
        PortType::Bits(1) => output.push(prefix.to_owned()),
        PortType::Bits(width) => {
            output.extend((0..*width).map(|index| format!("{prefix}[{index}]")));
        }
        PortType::Array(size, element) => {
            for index in 0..*size {
                collect_port_type_leaf_paths(&format!("{prefix}[{index}]"), element, output);
            }
        }
        PortType::Struct(members) => {
            for (name, member) in members {
                collect_port_type_leaf_paths(&format!("{prefix}.{name}"), member, output);
            }
        }
        PortType::Unknown => {}
    }
}

fn collect_native_sv_leaf_paths(prefix: &str, ty: &NativePortType, output: &mut Vec<String>) {
    match ty {
        NativePortType::Bits {
            width: 1,
            range: None | Some((0, 0)),
        } => output.push(prefix.to_owned()),
        NativePortType::Bits {
            range: Some((left, right)),
            ..
        } => {
            let lo = (*left).min(*right);
            let hi = (*left).max(*right);
            for index in lo..=hi {
                if index >= 0 {
                    output.push(format!("{prefix}[{index}]"));
                }
            }
        }
        NativePortType::Bits { width, range: None } => {
            output.extend((0..*width).map(|index| format!("{prefix}[{index}]")));
        }
        NativePortType::Array {
            left,
            right,
            element,
            ..
        } => {
            let lo = (*left).min(*right);
            let hi = (*left).max(*right);
            for index in lo..=hi {
                if index >= 0 {
                    collect_native_sv_leaf_paths(&format!("{prefix}[{index}]"), element, output);
                }
            }
        }
        NativePortType::Struct(members) => {
            for (name, member) in members {
                collect_native_sv_leaf_paths(&format!("{prefix}.{name}"), member, output);
            }
        }
        NativePortType::Unknown => {}
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TopPorts {
    pub ports: Vec<TopPort>,
}

impl TopPorts {
    pub fn get(&self, name: &str) -> Option<&TopPort> {
        self.ports.iter().find(|port| port.name == name)
    }

    pub fn is_native_sv(&self) -> bool {
        self.ports.iter().any(|port| port.sv_shape.is_some())
    }
}
