mod pins;
mod standards;

pub use standards::{ARTIX7_IO_STANDARDS, ICE40_IO_STANDARDS};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Board {
    Au,
    AuPlus,
    AuV2T35,
    AuV2T50,
    Cu,
    CuV2,
    PtV2T100,
    PtV2T200,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FpgaFamily {
    Artix7,
    Ice40,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Toolchain {
    Vivado,
    IceCube2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BoardSide {
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConverterVersion {
    V1,
    V2,
    PtAlpha,
}

impl ConverterVersion {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V1 => "V1",
            Self::V2 => "V2",
            Self::PtAlpha => "PT_ALPHA",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin {
    pub name: &'static str,
    pub fpga_pin: &'static str,
    pub bank: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BankVoltage {
    pub bank: u16,
    pub vcco: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinConverter {
    pub name: &'static str,
    pub side: BoardSide,
    pub version: ConverterVersion,
    pub pins: &'static [Pin],
    pub standards: &'static [IoStandard],
    pub bank_vcco: &'static [BankVoltage],
}

impl PinConverter {
    pub fn pin(&self, name: &str) -> Option<&'static Pin> {
        self.pins.iter().find(|pin| pin.name == name)
    }

    pub fn bank_voltages(&self, bank: u16) -> Option<&'static [&'static str]> {
        self.bank_vcco
            .iter()
            .find(|voltage| voltage.bank == bank)
            .map(|voltage| voltage.vcco)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinDirection {
    Input,
    Output,
    InOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinSlew {
    Fast,
    Slow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoStandard {
    pub name: &'static str,
    pub vcco: &'static str,
    pub input_any_vcco: bool,
    pub drive: Option<&'static [u8]>,
    pub slew: Option<&'static [PinSlew]>,
    pub directions: &'static [PinDirection],
    pub diff_term: bool,
    pub vref: Option<&'static str>,
}

pub const BOARDS: [Board; 8] = [
    Board::Au,
    Board::AuPlus,
    Board::AuV2T35,
    Board::AuV2T50,
    Board::Cu,
    Board::CuV2,
    Board::PtV2T100,
    Board::PtV2T200,
];

pub const BOARD_DISPLAY_ORDER: [Board; 8] = [
    Board::CuV2,
    Board::AuV2T35,
    Board::AuV2T50,
    Board::PtV2T100,
    Board::PtV2T200,
    Board::Au,
    Board::AuPlus,
    Board::Cu,
];

impl Board {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Au => "Alchitry Au",
            Self::AuPlus => "Alchitry Au+",
            Self::AuV2T35 => "Alchitry Au V2 35T",
            Self::AuV2T50 => "Alchitry Au V2 50T",
            Self::Cu => "Alchitry Cu",
            Self::CuV2 => "Alchitry Cu V2",
            Self::PtV2T100 => "Alchitry Pt V2 100T",
            Self::PtV2T200 => "Alchitry Pt V2 200T",
        }
    }

    pub const fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::Au => &["Au"],
            Self::AuPlus => &["Au+"],
            Self::AuV2T35 => &["AuV2-35T", "AuV2", "Alchitry Au V2"],
            Self::AuV2T50 => &["AuV2-50T"],
            Self::Cu => &["Cu"],
            Self::CuV2 => &["CuV2"],
            Self::PtV2T100 => &["PtV2-100T", "PtV2", "Alchitry Pt V2"],
            Self::PtV2T200 => &["PtV2-200T"],
        }
    }

    pub const fn fpga_part(self) -> &'static str {
        match self {
            Self::Au => "xc7a35tftg256-1",
            Self::AuPlus => "xc7a100tftg256-1",
            Self::AuV2T35 => "xc7a35tftg256-2",
            Self::AuV2T50 => "xc7a50tftg256-2",
            Self::Cu | Self::CuV2 => "ICE40HX8K-CB132IC",
            Self::PtV2T100 => "xc7a100tfgg484-2",
            Self::PtV2T200 => "xc7a200tfbg484-2",
        }
    }

    pub const fn family(self) -> FpgaFamily {
        match self {
            Self::Cu | Self::CuV2 => FpgaFamily::Ice40,
            _ => FpgaFamily::Artix7,
        }
    }

    pub const fn toolchain(self) -> Toolchain {
        match self.family() {
            FpgaFamily::Artix7 => Toolchain::Vivado,
            FpgaFamily::Ice40 => Toolchain::IceCube2,
        }
    }

    pub const fn ice_device(self) -> Option<&'static str> {
        match self.family() {
            FpgaFamily::Ice40 => Some("iCE40HX8K"),
            FpgaFamily::Artix7 => None,
        }
    }

    pub const fn ice_package(self) -> Option<&'static str> {
        match self.family() {
            FpgaFamily::Ice40 => Some("CB132"),
            FpgaFamily::Artix7 => None,
        }
    }

    /// SPI flash bus width used for the configuration bitstream, matching the
    /// values Alchitry Labs applies per board.
    pub const fn spi_bus_width(self) -> u8 {
        match self {
            Self::Au | Self::AuPlus => 2,
            Self::AuV2T35 | Self::AuV2T50 | Self::PtV2T100 | Self::PtV2T200 => 4,
            // Cu boards aren't supported by the Vivado build path; this value
            // is never used for them.
            Self::Cu | Self::CuV2 => 1,
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        BOARDS.into_iter().find(|board| {
            board.name().eq_ignore_ascii_case(name)
                || board
                    .aliases()
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(name))
        })
    }

    pub const fn converters(self) -> &'static [&'static PinConverter] {
        match self {
            Self::Au | Self::AuPlus => &pins::AU_CONVERTERS,
            Self::AuV2T35 | Self::AuV2T50 => &pins::AU_V2_CONVERTERS,
            Self::Cu => &pins::CU_CONVERTERS,
            Self::CuV2 => &pins::CU_V2_CONVERTERS,
            Self::PtV2T100 => &pins::PT_100_CONVERTERS,
            Self::PtV2T200 => &pins::PT_200_CONVERTERS,
        }
    }
}

impl std::fmt::Display for Board {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.name())
    }
}
