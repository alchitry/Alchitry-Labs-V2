use std::path::PathBuf;

use alchitry_boards::{FpgaFamily, IoStandard};
use alchitry_diagnostics::{Diagnostic, FileId};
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

pub trait ConstraintSource {
    fn format(&self) -> ConstraintFormat;
    fn parse(&self, source: &ConstraintFile) -> (ConstraintSet, Vec<Diagnostic>);
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConstraintSet {
    pub pins: Vec<PinConstraint>,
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PinAttributes {
    pub standard: Option<Located<String>>,
    pub pull: Option<Located<PinPull>>,
    pub drive: Option<Located<i32>>,
    pub slew: Option<Located<String>>,
    pub frequency_hz: Option<Located<u64>>,
    pub diff_term: Option<Located<bool>>,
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
    pub file: FileId,
    pub range: TextRange,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TopPorts {
    pub ports: Vec<TopPort>,
}

impl TopPorts {
    pub fn get(&self, name: &str) -> Option<&TopPort> {
        self.ports.iter().find(|port| port.name == name)
    }
}
