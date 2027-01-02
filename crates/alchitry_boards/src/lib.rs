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

/// Logical board pin assignments for the Alchitry Io element (V1 or V2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoPinout {
    pub version: ConverterVersion,
    pub leds: [[&'static str; 8]; 3],
    pub dips: [[&'static str; 8]; 3],
    pub buttons: [&'static str; 5],
    pub selects: [&'static str; 4],
    pub segments: [&'static str; 8],
}

pub const IO_V1_PINOUT: IoPinout = IoPinout {
    version: ConverterVersion::V1,
    leds: [
        ["B21", "B20", "B18", "B17", "B15", "B14", "B12", "B11"],
        ["B9", "B8", "B6", "B5", "B3", "B2", "A24", "A23"],
        ["A21", "A20", "A18", "A17", "A15", "A14", "A12", "A11"],
    ],
    dips: [
        ["B30", "B31", "B33", "B34", "B36", "B37", "B39", "B40"],
        ["B42", "B43", "B45", "B46", "B48", "B49", "A27", "A28"],
        ["A30", "A31", "A33", "A34", "A36", "A37", "A39", "A40"],
    ],
    buttons: ["B28", "B27", "B23", "B24", "C49"],
    selects: ["A9", "A8", "A42", "A43"],
    segments: ["A5", "A6", "A48", "A46", "A45", "A3", "A2", "A49"],
};

pub const IO_V2_PINOUT: IoPinout = IoPinout {
    version: ConverterVersion::V2,
    leds: [
        ["A70", "A72", "A76", "A78", "A77", "A75", "A71", "A69"],
        ["A65", "A63", "A59", "A57", "A53", "A51", "A47", "A45"],
        ["A41", "A39", "A35", "A33", "A29", "A27", "A30", "A34"],
    ],
    dips: [
        ["A66", "A64", "A60", "A58", "A54", "A52", "A48", "A46"],
        ["A42", "A40", "A36", "B18", "B16", "B12", "B10", "B6"],
        ["B4", "B3", "B5", "B9", "B11", "B15", "B17", "B21"],
    ],
    buttons: ["A24", "A22", "A18", "A16", "A28"],
    selects: ["A4", "A6", "A12", "A10"],
    segments: ["A9", "A3", "A21", "A15", "A11", "A5", "A23", "A17"],
};

impl IoPinout {
    pub const fn for_version(version: ConverterVersion) -> &'static Self {
        match version {
            ConverterVersion::V1 => &IO_V1_PINOUT,
            ConverterVersion::V2 | ConverterVersion::PtAlpha => &IO_V2_PINOUT,
        }
    }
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

    /// Authoritative FPGA logic and block-RAM capacities for this board.
    pub const fn resources(self) -> BoardResources {
        match self {
            Self::Cu | Self::CuV2 => BoardResources {
                logic_units: 7_680,
                logic_unit_label: "LCs",
                bram_blocks: 32,
                bram_label: "EBR",
                bram_kbits: 128,
            },
            Self::Au | Self::AuV2T35 => BoardResources {
                logic_units: 20_800,
                logic_unit_label: "LUTs",
                bram_blocks: 50,
                bram_label: "BRAM",
                bram_kbits: 1_800,
            },
            Self::AuV2T50 => BoardResources {
                logic_units: 32_600,
                logic_unit_label: "LUTs",
                bram_blocks: 75,
                bram_label: "BRAM",
                bram_kbits: 2_700,
            },
            Self::AuPlus | Self::PtV2T100 => BoardResources {
                logic_units: 63_400,
                logic_unit_label: "LUTs",
                bram_blocks: 135,
                bram_label: "BRAM",
                bram_kbits: 4_860,
            },
            Self::PtV2T200 => BoardResources {
                logic_units: 134_600,
                logic_unit_label: "LUTs",
                bram_blocks: 365,
                bram_label: "BRAM",
                bram_kbits: 13_140,
            },
        }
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

/// FPGA logic and block-RAM capacities for a target Alchitry board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardResources {
    /// Total 6-input LUTs (Artix-7) or 4-input Logic Cells (iCE40).
    pub logic_units: u32,
    /// Display label for logic units (`"LUTs"` on Artix-7, `"LCs"` on iCE40).
    pub logic_unit_label: &'static str,
    /// Total block-RAM tiles (`RAMB36E1` on Artix-7, `SB_RAM40_4K` on iCE40).
    pub bram_blocks: u32,
    /// Display label for block-RAM tiles (`"BRAM"` on Artix-7, `"EBR"` on iCE40).
    pub bram_label: &'static str,
    /// Total block-RAM capacity in kilobits.
    pub bram_kbits: u32,
}

impl std::fmt::Display for Board {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.name())
    }
}
