use alchitry_boards::{Board, BoardSide, ConverterVersion, FpgaFamily, PinConverter};
use gpui_kit::{Background, Hsla, linear_color_stop, linear_gradient, rgb};

use super::model::PinBankKind;

/// Visual pill style matching the Alchitry Pinouts & Custom Elements reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PinPillStyle {
    /// Standard single-ended IO (`#18e6e6`).
    Io,
    /// Differential-capable IO (`#197fc5`).
    IoDiff,
    /// Clock-capable input: MRCC / SRCC / GBIN (`#ffae00`).
    Clock,
    /// Multi-voltage bank IO or VBSEL (`#9e51dd`).
    MultiVoltage,
    /// Analog input / analog supply (`#007539`).
    Analog,
    /// Configuration / JTAG / SPI flash signal (`#ff79c6`).
    Config,
    /// 3.3V regulated power output (`#fade43`).
    Power3v3,
    /// Raw board supply VDD / +5V (`#ec2f2f`).
    PowerVdd,
    /// Ground (`#111111`).
    Ground,
    /// No connection (`#666666`).
    NoConnect,
    /// Multi-Gigabit Transceiver (`#3bdf50`).
    Mgt,
    /// Split diagonal pill: Differential IO (`#197fc5`) + Analog (`#007539`).
    DiffAnalog,
    /// Split diagonal pill: Multi-voltage (`#9e51dd`) + Clock (`#ffae00`).
    MultiClock,
    /// Split diagonal pill: Standard IO (`#18e6e6`) + Config (`#ff79c6`).
    IoConfig,
}

impl PinPillStyle {
    pub(crate) fn primary_color(self) -> Hsla {
        match self {
            Self::Io | Self::IoConfig => rgb(0x18e6e6).into(),
            Self::IoDiff | Self::DiffAnalog => rgb(0x197fc5).into(),
            Self::Clock => rgb(0xffae00).into(),
            Self::MultiVoltage | Self::MultiClock => rgb(0x9e51dd).into(),
            Self::Analog => rgb(0x007539).into(),
            Self::Config => rgb(0xff79c6).into(),
            Self::Power3v3 => rgb(0xfade43).into(),
            Self::PowerVdd => rgb(0xec2f2f).into(),
            Self::Ground => rgb(0x111111).into(),
            Self::NoConnect => rgb(0x666666).into(),
            Self::Mgt => rgb(0x3bdf50).into(),
        }
    }

    pub(crate) fn secondary_color(self) -> Option<Hsla> {
        match self {
            Self::DiffAnalog => Some(rgb(0x007539).into()),
            Self::MultiClock => Some(rgb(0xffae00).into()),
            Self::IoConfig => Some(rgb(0xff79c6).into()),
            _ => None,
        }
    }

    pub(crate) fn background(self) -> Background {
        if let Some(secondary) = self.secondary_color() {
            linear_gradient(
                135.0,
                linear_color_stop(self.primary_color(), 0.45),
                linear_color_stop(secondary, 0.55),
            )
        } else {
            self.primary_color().into()
        }
    }

    pub(crate) fn text_color(self) -> Hsla {
        match self {
            Self::Ground => rgb(0xffffff).into(),
            Self::Analog => rgb(0xf2fff7).into(),
            _ => rgb(0x0a0d10).into(),
        }
    }

    pub(crate) const fn legend_label(self) -> &'static str {
        match self {
            Self::Io => "IO",
            Self::IoDiff => "IO N/P",
            Self::Clock => "Clock",
            Self::MultiVoltage => "Multi-V",
            Self::Analog => "Analog",
            Self::Config => "CONFIG",
            Self::Power3v3 => "+3.3V",
            Self::PowerVdd => "VDD",
            Self::Ground => "GND",
            Self::NoConnect => "-",
            Self::Mgt => "MGT",
            Self::DiffAnalog => "IO N/P A",
            Self::MultiClock => "MV Clock",
            Self::IoConfig => "IO/CFG",
        }
    }

    pub(crate) const fn legend_tooltip(self) -> &'static str {
        match self {
            Self::Io => {
                "Standard 3.3V IO (SDA/SCL also connect to QWIIC; 1.35V pins are not 3.3V tolerant)"
            }
            Self::IoDiff => "Differential-capable IO pair (N/P)",
            Self::Clock => {
                "Clock-capable input (MRCC/SRCC on Au/Pt, GBIN on Cu; single-ended clocks use the P pin)"
            }
            Self::MultiVoltage => "Multi-voltage IO (VCCO selectable via VBSEL A / VBSEL B)",
            Self::Analog => "Analog signal / XADC input (1V input range) or analog reference",
            Self::Config => "Configuration / JTAG / SPI flash signal",
            Self::Power3v3 => "3.3V regulated power output",
            Self::PowerVdd => "5V–12V board supply (5V when powered via USB)",
            Self::Ground => "Ground",
            Self::NoConnect => "No connection",
            Self::Mgt => "Multi-Gigabit Transceiver (GTP TX/RX/CLK)",
            Self::DiffAnalog => "Differential IO with XADC analog input capability",
            Self::MultiClock => "Multi-voltage clock-capable differential IO",
            Self::IoConfig => "Standard IO shared with configuration boot-select (CBSEL)",
        }
    }
}

/// One physical pin position on a board connector header (assignable or fixed power/GND/NC/config).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PhysicalPinSlot {
    /// Physical connector pin number (1..=80 on V2 Bank A/B, 1..=50 on V2 Control and V1 Banks A–D).
    pub connector_pin: u16,
    /// Reference label displayed on the pill when unassigned (e.g. `"IO N"`, `"IO P - MRCC"`, `"GND"`, `"+3.3V"`).
    pub label: &'static str,
    /// Color style matching the Alchitry pinouts reference.
    pub style: PinPillStyle,
    /// Matching assignable pin name in `alchitry_boards` (e.g. `"A3"`, `"LED0"`, `"RESET"`, `"C29"`),
    /// or `None` for non-assignable physical pins.
    pub board_pin: Option<String>,
    /// Concise functional note shown in hover tooltips and the selected-pin inspector.
    pub description: &'static str,
}

/// One horizontal row of a dual-row physical connector (`left` pin opposite `right` pin).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConnectorRow {
    pub left: PhysicalPinSlot,
    pub right: PhysicalPinSlot,
}

/// Complete physical pinout of one board header connector (Bank A, Bank B, Control, etc.).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PhysicalConnectorSpec {
    pub kind: PinBankKind,
    pub title: &'static str,
    pub short_title: &'static str,
    pub pin_count: u16,
    pub rows: Vec<ConnectorRow>,
}

/// Complete physical connector layout for a board and active converter (side / pinout version).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BoardConnectorLayout {
    pub is_v2: bool,
    pub is_bottom: bool,
    pub connectors: Vec<PhysicalConnectorSpec>,
    pub legend_styles: Vec<PinPillStyle>,
}

/// Builds the physical connector layout for `board` and its active `converter`.
pub(crate) fn build_board_connector_layout(
    board: Board,
    converter: &PinConverter,
) -> BoardConnectorLayout {
    if converter.version == ConverterVersion::V1 {
        build_v1_layout(board, converter)
    } else {
        build_v2_layout(board, converter)
    }
}

fn build_v2_layout(board: Board, converter: &PinConverter) -> BoardConnectorLayout {
    let is_bottom = converter.side == BoardSide::Bottom;
    let bank_a_rows = (0u16..40)
        .map(|row| {
            let odd = row * 2 + 1;
            let even = row * 2 + 2;
            ConnectorRow {
                left: v2_bank_a_slot(board, converter, odd, is_bottom),
                right: v2_bank_a_slot(board, converter, even, is_bottom),
            }
        })
        .collect();

    let bank_b_rows = (0u16..40)
        .map(|row| {
            let odd = row * 2 + 1;
            let even = row * 2 + 2;
            ConnectorRow {
                left: v2_bank_b_slot(board, converter, odd, is_bottom),
                right: v2_bank_b_slot(board, converter, even, is_bottom),
            }
        })
        .collect();

    let control_rows = (0u16..25)
        .map(|row| {
            let odd = row * 2 + 1;
            let even = row * 2 + 2;
            ConnectorRow {
                left: v2_control_slot(board, converter, odd),
                right: v2_control_slot(board, converter, even),
            }
        })
        .collect();

    let legend_styles = match board {
        Board::CuV2 => vec![
            PinPillStyle::Io,
            PinPillStyle::Clock,
            PinPillStyle::Config,
            PinPillStyle::Power3v3,
            PinPillStyle::PowerVdd,
            PinPillStyle::Ground,
            PinPillStyle::NoConnect,
        ],
        Board::AuV2T35 | Board::AuV2T50 => vec![
            PinPillStyle::Io,
            PinPillStyle::IoDiff,
            PinPillStyle::Clock,
            PinPillStyle::MultiVoltage,
            PinPillStyle::Analog,
            PinPillStyle::Config,
            PinPillStyle::Power3v3,
            PinPillStyle::PowerVdd,
            PinPillStyle::Ground,
        ],
        Board::PtV2T100 | Board::PtV2T200 if is_bottom => vec![
            PinPillStyle::IoDiff,
            PinPillStyle::Clock,
            PinPillStyle::Mgt,
            PinPillStyle::MultiVoltage,
            PinPillStyle::Analog,
            PinPillStyle::Config,
            PinPillStyle::Power3v3,
            PinPillStyle::PowerVdd,
            PinPillStyle::Ground,
        ],
        Board::PtV2T100 | Board::PtV2T200 => vec![
            PinPillStyle::IoDiff,
            PinPillStyle::Clock,
            PinPillStyle::MultiVoltage,
            PinPillStyle::Analog,
            PinPillStyle::Config,
            PinPillStyle::Power3v3,
            PinPillStyle::PowerVdd,
            PinPillStyle::Ground,
        ],
        _ => vec![
            PinPillStyle::Io,
            PinPillStyle::IoDiff,
            PinPillStyle::Clock,
            PinPillStyle::Ground,
        ],
    };

    BoardConnectorLayout {
        is_v2: true,
        is_bottom,
        connectors: vec![
            PhysicalConnectorSpec {
                kind: PinBankKind::HeaderA,
                title: "Bank A",
                short_title: "Bank A",
                pin_count: 80,
                rows: bank_a_rows,
            },
            PhysicalConnectorSpec {
                kind: PinBankKind::HeaderB,
                title: "Bank B",
                short_title: "Bank B",
                pin_count: 80,
                rows: bank_b_rows,
            },
            PhysicalConnectorSpec {
                kind: PinBankKind::Control,
                title: "Control",
                short_title: "Control",
                pin_count: 50,
                rows: control_rows,
            },
        ],
        legend_styles,
    }
}

/// Returns `true` when 80-pin DF40 pin `pin` (1..=80) is a ground row (`1,2`, `7,8`, …, `79,80`).
fn is_v2_gnd(pin: u16) -> bool {
    ((pin - 1) / 2).is_multiple_of(3)
}

/// For non-GND pins on an 80-pin V2 Artix-7 header, returns `true` for the `P` pin of each pair.
fn is_v2_diff_p(pin: u16) -> bool {
    ((pin - 1) / 2) % 3 == 2
}

fn resolved_pin(converter: &PinConverter, name: String) -> Option<String> {
    converter.pin(&name).map(|_| name)
}

fn v2_bank_a_slot(
    board: Board,
    converter: &PinConverter,
    pin: u16,
    is_bottom: bool,
) -> PhysicalPinSlot {
    if is_v2_gnd(pin) {
        return PhysicalPinSlot {
            connector_pin: pin,
            label: "GND",
            style: PinPillStyle::Ground,
            board_pin: None,
            description: "Ground",
        };
    }

    let board_pin = resolved_pin(converter, format!("A{pin}"));
    match board {
        Board::CuV2 => {
            let (label, style, description) = match pin {
                41 | 42 | 47 | 48 => (
                    "IO - GBIN",
                    PinPillStyle::Clock,
                    "Clock-capable global buffer input (GBIN)",
                ),
                _ => ("IO", PinPillStyle::Io, "Standard 3.3V IO"),
            };
            PhysicalPinSlot {
                connector_pin: pin,
                label,
                style,
                board_pin,
                description,
            }
        }
        Board::AuV2T35 | Board::AuV2T50 | Board::PtV2T100 | Board::PtV2T200 => {
            let is_p = is_v2_diff_p(pin);
            let (label, style, description) = match pin {
                39 | 45 => (
                    "IO N - MRCC",
                    PinPillStyle::Clock,
                    "Multi-region clock-capable differential N input",
                ),
                41 | 47 => (
                    "IO P - MRCC",
                    PinPillStyle::Clock,
                    "Multi-region clock-capable differential P input (use P for single-ended clocks)",
                ),
                40 | 46 => (
                    "IO N - SRCC",
                    PinPillStyle::Clock,
                    "Single-region clock-capable differential N input",
                ),
                42 | 48 => (
                    "IO P - SRCC",
                    PinPillStyle::Clock,
                    "Single-region clock-capable differential P input (use P for single-ended clocks)",
                ),
                57..=78 if !is_bottom => (
                    if is_p { "IO P A" } else { "IO N A" },
                    PinPillStyle::DiffAnalog,
                    "Differential-capable IO + XADC 1V analog input",
                ),
                _ => (
                    if is_p { "IO P" } else { "IO N" },
                    PinPillStyle::IoDiff,
                    "Differential-capable 3.3V IO",
                ),
            };
            PhysicalPinSlot {
                connector_pin: pin,
                label,
                style,
                board_pin,
                description,
            }
        }
        _ => PhysicalPinSlot {
            connector_pin: pin,
            label: "IO",
            style: PinPillStyle::Io,
            board_pin,
            description: "Standard IO",
        },
    }
}

fn v2_bank_b_slot(
    board: Board,
    converter: &PinConverter,
    pin: u16,
    is_bottom: bool,
) -> PhysicalPinSlot {
    if is_v2_gnd(pin) {
        return PhysicalPinSlot {
            connector_pin: pin,
            label: "GND",
            style: PinPillStyle::Ground,
            board_pin: None,
            description: "Ground",
        };
    }

    let board_pin = resolved_pin(converter, format!("B{pin}"));
    match board {
        Board::CuV2 => {
            let (label, style, description) = match pin {
                33 => (
                    "IO - SDA",
                    PinPillStyle::Io,
                    "Standard IO (shared with QWIIC I2C SDA)",
                ),
                35 => (
                    "IO - SCL",
                    PinPillStyle::Io,
                    "Standard IO (shared with QWIIC I2C SCL)",
                ),
                34 => (
                    "IO - CBSEL0",
                    PinPillStyle::IoConfig,
                    "Standard IO / iCE40 boot image select CBSEL0",
                ),
                36 => (
                    "IO - CBSEL1",
                    PinPillStyle::IoConfig,
                    "Standard IO / iCE40 boot image select CBSEL1",
                ),
                41 | 42 => (
                    "IO - GBIN",
                    PinPillStyle::Clock,
                    "Clock-capable global buffer input (GBIN)",
                ),
                40 | 45..=78 => ("-", PinPillStyle::NoConnect, "No connection on Cu V2"),
                _ => ("IO", PinPillStyle::Io, "Standard 3.3V IO"),
            };
            PhysicalPinSlot {
                connector_pin: pin,
                label,
                style,
                board_pin,
                description,
            }
        }
        Board::AuV2T35 | Board::AuV2T50 => {
            let is_p = is_v2_diff_p(pin);
            let (label, style, description) = match pin {
                33 => (
                    "IO - SDA",
                    PinPillStyle::Io,
                    "Standard IO (shared with QWIIC I2C SDA)",
                ),
                35 => (
                    "IO - SCL",
                    PinPillStyle::Io,
                    "Standard IO (shared with QWIIC I2C SCL)",
                ),
                39 | 40 => (
                    "IO N - SRCC",
                    PinPillStyle::Clock,
                    "Single-region clock-capable differential N input",
                ),
                41 | 42 => (
                    "IO P - SRCC",
                    PinPillStyle::Clock,
                    "Single-region clock-capable differential P input (use P for single-ended clocks)",
                ),
                45 => (
                    "IO N - MRCC",
                    PinPillStyle::Clock,
                    "Multi-region clock-capable differential N input",
                ),
                47 => (
                    "IO P - MRCC",
                    PinPillStyle::Clock,
                    "Multi-region clock-capable differential P input (use P for single-ended clocks)",
                ),
                46 | 48 => (
                    "IO - 1.35V",
                    PinPillStyle::Io,
                    "1.35V bank IO (not 3.3V tolerant)",
                ),
                51..=78 => (
                    if is_p { "IO P MV" } else { "IO N MV" },
                    PinPillStyle::MultiVoltage,
                    "Multi-voltage differential IO (3.3V / 2.5V / 1.8V via VBSEL A & B)",
                ),
                _ => (
                    if is_p { "IO P" } else { "IO N" },
                    PinPillStyle::IoDiff,
                    "Differential-capable 3.3V IO",
                ),
            };
            PhysicalPinSlot {
                connector_pin: pin,
                label,
                style,
                board_pin,
                description,
            }
        }
        Board::PtV2T100 | Board::PtV2T200 if is_bottom => {
            let is_p = is_v2_diff_p(pin);
            let (label, style, description) = match pin {
                39 | 45 => (
                    "IO N - MRCC",
                    PinPillStyle::Clock,
                    "Multi-region clock-capable differential N input",
                ),
                41 | 47 => (
                    "IO P - MRCC",
                    PinPillStyle::Clock,
                    "Multi-region clock-capable differential P input (use P for single-ended clocks)",
                ),
                40 | 46 => (
                    "IO N - SRCC",
                    PinPillStyle::Clock,
                    "Single-region clock-capable differential N input",
                ),
                42 | 48 => (
                    "IO P - SRCC",
                    PinPillStyle::Clock,
                    "Single-region clock-capable differential P input (use P for single-ended clocks)",
                ),
                51 => (
                    "MGT CLK0 N",
                    PinPillStyle::Mgt,
                    "GTP transceiver ref clock 0 N",
                ),
                52 => (
                    "MGT CLK1 N",
                    PinPillStyle::Mgt,
                    "GTP transceiver ref clock 1 N",
                ),
                53 => (
                    "MGT CLK0 P",
                    PinPillStyle::Mgt,
                    "GTP transceiver ref clock 0 P",
                ),
                54 => (
                    "MGT CLK1 P",
                    PinPillStyle::Mgt,
                    "GTP transceiver ref clock 1 P",
                ),
                57 => (
                    "MGT TX0 N",
                    PinPillStyle::Mgt,
                    "GTP transceiver TX lane 0 N",
                ),
                58 => (
                    "MGT RX0 N",
                    PinPillStyle::Mgt,
                    "GTP transceiver RX lane 0 N",
                ),
                59 => (
                    "MGT TX0 P",
                    PinPillStyle::Mgt,
                    "GTP transceiver TX lane 0 P",
                ),
                60 => (
                    "MGT RX0 P",
                    PinPillStyle::Mgt,
                    "GTP transceiver RX lane 0 P",
                ),
                63 => (
                    "MGT TX1 N",
                    PinPillStyle::Mgt,
                    "GTP transceiver TX lane 1 N",
                ),
                64 => (
                    "MGT RX1 N",
                    PinPillStyle::Mgt,
                    "GTP transceiver RX lane 1 N",
                ),
                65 => (
                    "MGT TX1 P",
                    PinPillStyle::Mgt,
                    "GTP transceiver TX lane 1 P",
                ),
                66 => (
                    "MGT RX1 P",
                    PinPillStyle::Mgt,
                    "GTP transceiver RX lane 1 P",
                ),
                69 => (
                    "MGT TX2 N",
                    PinPillStyle::Mgt,
                    "GTP transceiver TX lane 2 N",
                ),
                70 => (
                    "MGT RX2 N",
                    PinPillStyle::Mgt,
                    "GTP transceiver RX lane 2 N",
                ),
                71 => (
                    "MGT TX2 P",
                    PinPillStyle::Mgt,
                    "GTP transceiver TX lane 2 P",
                ),
                72 => (
                    "MGT RX2 P",
                    PinPillStyle::Mgt,
                    "GTP transceiver RX lane 2 P",
                ),
                75 => (
                    "MGT TX3 N",
                    PinPillStyle::Mgt,
                    "GTP transceiver TX lane 3 N",
                ),
                76 => (
                    "MGT RX3 N",
                    PinPillStyle::Mgt,
                    "GTP transceiver RX lane 3 N",
                ),
                77 => (
                    "MGT TX3 P",
                    PinPillStyle::Mgt,
                    "GTP transceiver TX lane 3 P",
                ),
                78 => (
                    "MGT RX3 P",
                    PinPillStyle::Mgt,
                    "GTP transceiver RX lane 3 P",
                ),
                _ => (
                    if is_p { "IO P" } else { "IO N" },
                    PinPillStyle::IoDiff,
                    "Differential-capable 3.3V IO",
                ),
            };
            PhysicalPinSlot {
                connector_pin: pin,
                label,
                style,
                board_pin,
                description,
            }
        }
        Board::PtV2T100 | Board::PtV2T200 => {
            let is_p = is_v2_diff_p(pin);
            let (label, style, description) = match pin {
                22 | 28 => (
                    "IO N - SRCC",
                    PinPillStyle::Clock,
                    "Single-region clock-capable differential N input",
                ),
                24 | 30 => (
                    "IO P - SRCC",
                    PinPillStyle::Clock,
                    "Single-region clock-capable differential P input (use P for single-ended clocks)",
                ),
                27 => (
                    "IO N - MRCC",
                    PinPillStyle::Clock,
                    "Multi-region clock-capable differential N input",
                ),
                29 => (
                    "IO P - MRCC",
                    PinPillStyle::Clock,
                    "Multi-region clock-capable differential P input (use P for single-ended clocks)",
                ),
                39 | 45 => (
                    "IO N MV - MRCC",
                    PinPillStyle::MultiClock,
                    "Multi-voltage multi-region clock-capable differential N input",
                ),
                41 | 47 => (
                    "IO P MV - MRCC",
                    PinPillStyle::MultiClock,
                    "Multi-voltage multi-region clock-capable differential P input",
                ),
                40 | 46 => (
                    "IO N MV - SRCC",
                    PinPillStyle::MultiClock,
                    "Multi-voltage single-region clock-capable differential N input",
                ),
                42 | 48 => (
                    "IO P MV - SRCC",
                    PinPillStyle::MultiClock,
                    "Multi-voltage single-region clock-capable differential P input",
                ),
                33..=36 | 51..=78 => (
                    if is_p { "IO P MV" } else { "IO N MV" },
                    PinPillStyle::MultiVoltage,
                    "Multi-voltage differential IO (3.3V / 2.5V / 1.8V via VBSEL A & B)",
                ),
                _ => (
                    if is_p { "IO P" } else { "IO N" },
                    PinPillStyle::IoDiff,
                    "Differential-capable 3.3V IO",
                ),
            };
            PhysicalPinSlot {
                connector_pin: pin,
                label,
                style,
                board_pin,
                description,
            }
        }
        _ => PhysicalPinSlot {
            connector_pin: pin,
            label: "IO",
            style: PinPillStyle::Io,
            board_pin,
            description: "Standard IO",
        },
    }
}

fn v2_control_slot(board: Board, converter: &PinConverter, pin: u16) -> PhysicalPinSlot {
    if pin <= 16 {
        return if pin % 2 == 1 {
            PhysicalPinSlot {
                connector_pin: pin,
                label: "+3.3V",
                style: PinPillStyle::Power3v3,
                board_pin: None,
                description: "3.3V regulated power output",
            }
        } else {
            PhysicalPinSlot {
                connector_pin: pin,
                label: "VDD",
                style: PinPillStyle::PowerVdd,
                board_pin: None,
                description: "5V–12V board supply (5V via USB)",
            }
        };
    }
    if pin <= 28 {
        return PhysicalPinSlot {
            connector_pin: pin,
            label: "GND",
            style: PinPillStyle::Ground,
            board_pin: None,
            description: "Ground",
        };
    }

    match board {
        Board::CuV2 => {
            let (label, style, mapped, description): (
                &'static str,
                PinPillStyle,
                Option<&'static str>,
                &'static str,
            ) = match pin {
                29 => ("LED 0", PinPillStyle::Io, Some("LED0"), "On-board LED 0"),
                30 => ("LED 4", PinPillStyle::Io, Some("LED4"), "On-board LED 4"),
                31 => ("LED 1", PinPillStyle::Io, Some("LED1"), "On-board LED 1"),
                32 => ("LED 5", PinPillStyle::Io, Some("LED5"), "On-board LED 5"),
                33 => ("LED 2", PinPillStyle::Io, Some("LED2"), "On-board LED 2"),
                34 => ("LED 6", PinPillStyle::Io, Some("LED6"), "On-board LED 6"),
                35 => ("LED 3", PinPillStyle::Io, Some("LED3"), "On-board LED 3"),
                36 => ("LED 7", PinPillStyle::Io, Some("LED7"), "On-board LED 7"),
                37 => (
                    "RESET",
                    PinPillStyle::Io,
                    Some("RESET"),
                    "On-board Reset button (active low)",
                ),
                39 => (
                    "DONE",
                    PinPillStyle::Config,
                    None,
                    "FPGA configuration DONE status",
                ),
                41 => (
                    "C_RESET",
                    PinPillStyle::Config,
                    None,
                    "iCE40 configuration reset (CRESET_B)",
                ),
                43 => (
                    "ICE SS",
                    PinPillStyle::Config,
                    Some("SPI_SS"),
                    "Configuration SPI flash chip select",
                ),
                45 => (
                    "ICE SCK",
                    PinPillStyle::Config,
                    Some("SPI_SCK"),
                    "Configuration SPI flash clock",
                ),
                47 => (
                    "ICE MISO",
                    PinPillStyle::Config,
                    Some("SPI_MISO"),
                    "Configuration SPI flash MISO",
                ),
                49 => (
                    "ICE MOSI",
                    PinPillStyle::Config,
                    Some("SPI_MOSI"),
                    "Configuration SPI flash MOSI",
                ),
                _ => ("-", PinPillStyle::NoConnect, None, "No connection"),
            };
            PhysicalPinSlot {
                connector_pin: pin,
                label,
                style,
                board_pin: mapped.and_then(|name| resolved_pin(converter, name.to_owned())),
                description,
            }
        }
        Board::AuV2T35 | Board::AuV2T50 => {
            let (label, style, mapped, description): (
                &'static str,
                PinPillStyle,
                Option<&'static str>,
                &'static str,
            ) = match pin {
                29 => ("LED 0", PinPillStyle::Io, Some("LED0"), "On-board LED 0"),
                30 => ("LED 4", PinPillStyle::Io, Some("LED4"), "On-board LED 4"),
                31 => ("LED 1", PinPillStyle::Io, Some("LED1"), "On-board LED 1"),
                32 => ("LED 5", PinPillStyle::Io, Some("LED5"), "On-board LED 5"),
                33 => ("LED 2", PinPillStyle::Io, Some("LED2"), "On-board LED 2"),
                34 => ("LED 6", PinPillStyle::Io, Some("LED6"), "On-board LED 6"),
                35 => ("LED 3", PinPillStyle::Io, Some("LED3"), "On-board LED 3"),
                36 => ("LED 7", PinPillStyle::Io, Some("LED7"), "On-board LED 7"),
                37 => (
                    "RESET",
                    PinPillStyle::Io,
                    Some("RESET"),
                    "On-board Reset button (active low)",
                ),
                38 => (
                    "VBSEL A",
                    PinPillStyle::MultiVoltage,
                    None,
                    "Multi-voltage bank VCCO selector A",
                ),
                39 => (
                    "DONE",
                    PinPillStyle::Config,
                    None,
                    "FPGA configuration DONE status",
                ),
                40 => (
                    "VBSEL B",
                    PinPillStyle::MultiVoltage,
                    None,
                    "Multi-voltage bank VCCO selector B",
                ),
                41 => (
                    "PROGRAM",
                    PinPillStyle::Config,
                    None,
                    "FPGA PROGRAM_B reconfiguration trigger",
                ),
                42 => ("A1.8V", PinPillStyle::Analog, None, "1.8V analog supply"),
                43 => ("TMS", PinPillStyle::Config, None, "JTAG Test Mode Select"),
                44 => (
                    "AV P",
                    PinPillStyle::Analog,
                    Some("VP"),
                    "Dedicated XADC analog input positive (VP, 1V max)",
                ),
                45 => ("TCK", PinPillStyle::Config, None, "JTAG Test Clock"),
                46 => (
                    "AV N",
                    PinPillStyle::Analog,
                    Some("VN"),
                    "Dedicated XADC analog input negative (VN, 1V max)",
                ),
                47 => ("TDI", PinPillStyle::Config, None, "JTAG Test Data In"),
                48 => ("AREF", PinPillStyle::Analog, None, "XADC analog reference"),
                49 => ("TDO", PinPillStyle::Config, None, "JTAG Test Data Out"),
                50 => ("AGND", PinPillStyle::Analog, None, "Analog ground"),
                _ => ("-", PinPillStyle::NoConnect, None, "No connection"),
            };
            PhysicalPinSlot {
                connector_pin: pin,
                label,
                style,
                board_pin: mapped.and_then(|name| resolved_pin(converter, name.to_owned())),
                description,
            }
        }
        Board::PtV2T100 | Board::PtV2T200 => {
            let (label, style, mapped, description): (
                &'static str,
                PinPillStyle,
                Option<&'static str>,
                &'static str,
            ) = match pin {
                29 => (
                    "IO N",
                    PinPillStyle::IoDiff,
                    Some("C29"),
                    "Control header differential IO N",
                ),
                30 => (
                    "IO N",
                    PinPillStyle::IoDiff,
                    Some("C30"),
                    "Control header differential IO N",
                ),
                31 => (
                    "IO P",
                    PinPillStyle::IoDiff,
                    Some("C31"),
                    "Control header differential IO P",
                ),
                32 => (
                    "IO P",
                    PinPillStyle::IoDiff,
                    Some("C32"),
                    "Control header differential IO P",
                ),
                33 => (
                    "IO N",
                    PinPillStyle::IoDiff,
                    Some("C33"),
                    "Control header differential IO N",
                ),
                34 => (
                    "IO N",
                    PinPillStyle::IoDiff,
                    Some("C34"),
                    "Control header differential IO N",
                ),
                35 => (
                    "IO P",
                    PinPillStyle::IoDiff,
                    Some("C35"),
                    "Control header differential IO P",
                ),
                36 => (
                    "IO P",
                    PinPillStyle::IoDiff,
                    Some("C36"),
                    "Control header differential IO P",
                ),
                37 => (
                    "RESET",
                    PinPillStyle::Io,
                    Some("RESET"),
                    "On-board Reset button (active low)",
                ),
                38 => (
                    "VBSEL A",
                    PinPillStyle::MultiVoltage,
                    None,
                    "Multi-voltage bank VCCO selector A",
                ),
                39 => (
                    "DONE",
                    PinPillStyle::Config,
                    None,
                    "FPGA configuration DONE status",
                ),
                40 => (
                    "VBSEL B",
                    PinPillStyle::MultiVoltage,
                    None,
                    "Multi-voltage bank VCCO selector B",
                ),
                41 => (
                    "PROGRAM",
                    PinPillStyle::Config,
                    None,
                    "FPGA PROGRAM_B reconfiguration trigger",
                ),
                42 => ("A1.8V", PinPillStyle::Analog, None, "1.8V analog supply"),
                43 => ("TDI", PinPillStyle::Config, None, "JTAG Test Data In"),
                44 => (
                    "AV P",
                    PinPillStyle::Analog,
                    Some("VP"),
                    "Dedicated XADC analog input positive (VP, 1V max)",
                ),
                45 => ("TDO", PinPillStyle::Config, None, "JTAG Test Data Out"),
                46 => (
                    "AV N",
                    PinPillStyle::Analog,
                    Some("VN"),
                    "Dedicated XADC analog input negative (VN, 1V max)",
                ),
                47 => ("TMS", PinPillStyle::Config, None, "JTAG Test Mode Select"),
                48 => ("AREF", PinPillStyle::Analog, None, "XADC analog reference"),
                49 => ("TCK", PinPillStyle::Config, None, "JTAG Test Clock"),
                50 => ("AGND", PinPillStyle::Analog, None, "Analog ground"),
                _ => ("-", PinPillStyle::NoConnect, None, "No connection"),
            };
            PhysicalPinSlot {
                connector_pin: pin,
                label,
                style,
                board_pin: mapped.and_then(|name| resolved_pin(converter, name.to_owned())),
                description,
            }
        }
        _ => PhysicalPinSlot {
            connector_pin: pin,
            label: "-",
            style: PinPillStyle::NoConnect,
            board_pin: None,
            description: "No connection",
        },
    }
}

fn build_v1_layout(board: Board, converter: &PinConverter) -> BoardConnectorLayout {
    let make_bank = |kind: PinBankKind, prefix: char, title: &'static str| {
        // V1 50-pin Samtec connectors pair pin 1..=25 directly opposite pin 50..=26.
        let rows = (1u16..=25)
            .map(|left_num| {
                let right_num = 51 - left_num;
                ConnectorRow {
                    left: v1_slot(board, converter, prefix, left_num),
                    right: v1_slot(board, converter, prefix, right_num),
                }
            })
            .collect();
        PhysicalConnectorSpec {
            kind,
            title,
            short_title: title,
            pin_count: 50,
            rows,
        }
    };

    let legend_styles = match board.family() {
        FpgaFamily::Ice40 => vec![
            PinPillStyle::Io,
            PinPillStyle::Clock,
            PinPillStyle::Config,
            PinPillStyle::Power3v3,
            PinPillStyle::PowerVdd,
            PinPillStyle::Ground,
            PinPillStyle::NoConnect,
        ],
        FpgaFamily::Artix7 => vec![
            PinPillStyle::Io,
            PinPillStyle::IoDiff,
            PinPillStyle::Clock,
            PinPillStyle::MultiVoltage,
            PinPillStyle::Analog,
            PinPillStyle::Config,
            PinPillStyle::Power3v3,
            PinPillStyle::PowerVdd,
            PinPillStyle::Ground,
            PinPillStyle::NoConnect,
        ],
    };

    BoardConnectorLayout {
        is_v2: false,
        is_bottom: false,
        connectors: vec![
            make_bank(PinBankKind::HeaderA, 'A', "Bank A"),
            make_bank(PinBankKind::HeaderB, 'B', "Bank B"),
            make_bank(PinBankKind::HeaderC, 'C', "Bank C"),
            make_bank(PinBankKind::HeaderD, 'D', "Bank D"),
        ],
        legend_styles,
    }
}

fn v1_slot(board: Board, converter: &PinConverter, bank_prefix: char, pin: u16) -> PhysicalPinSlot {
    // Power & ground rails appear at every 3rd pin on each side of the 50-pin V1 connector:
    // Side 1 (1..=25): 1, 4, 7, 10, 13, 16, 19, 22, 25
    // Side 2 (50..=26): 50, 47, 44, 41, 38, 35, 32, 29, 26
    let is_rail = if pin <= 25 {
        (pin - 1).is_multiple_of(3)
    } else {
        (50 - pin).is_multiple_of(3)
    };
    if is_rail {
        let is_power_rail = if pin <= 25 {
            ((pin - 1) / 3) % 2 == 1
        } else {
            ((50 - pin) / 3) % 2 == 1 || pin == 50
        };
        if !is_power_rail {
            return PhysicalPinSlot {
                connector_pin: pin,
                label: "GND",
                style: PinPillStyle::Ground,
                board_pin: None,
                description: "Ground",
            };
        }
        let is_raw_5v = (bank_prefix == 'A' && pin > 25) || (bank_prefix == 'C' && pin <= 25);
        return if is_raw_5v {
            PhysicalPinSlot {
                connector_pin: pin,
                label: "VDD",
                style: PinPillStyle::PowerVdd,
                board_pin: None,
                description: "Raw +5V / VIN board supply",
            }
        } else {
            PhysicalPinSlot {
                connector_pin: pin,
                label: "+3.3V",
                style: PinPillStyle::Power3v3,
                board_pin: None,
                description: "3.3V regulated power output",
            }
        };
    }

    let pin_name = format!("{bank_prefix}{pin}");
    let is_artix = board.family() == FpgaFamily::Artix7;

    if let Some(board_pin_info) = converter.pin(&pin_name) {
        let is_mv = is_artix && board_pin_info.bank == 34;
        let (label, style, description) = if !is_artix {
            ("IO", PinPillStyle::Io, "Standard 3.3V IO")
        } else if is_mv {
            (
                "IO MV",
                PinPillStyle::MultiVoltage,
                "Dual-voltage differential IO (3.3V / 1.8V via VBSEL)",
            )
        } else {
            (
                "IO Diff",
                PinPillStyle::IoDiff,
                "Differential-capable 3.3V IO",
            )
        };
        return PhysicalPinSlot {
            connector_pin: pin,
            label,
            style,
            board_pin: Some(pin_name),
            description,
        };
    }

    if bank_prefix == 'D' {
        let (label, style, description) = match pin {
            2 | 3 | 5 | 6 | 45 | 46 | 48 | 49 => (
                "LED",
                PinPillStyle::Io,
                "On-board LED breakout (assign via LED0–LED7 in On-Board)",
            ),
            14 => (
                "USB TX",
                PinPillStyle::Config,
                "USB UART TX breakout (assign via USB_TX in USB & SPI)",
            ),
            15 => (
                "USB RX",
                PinPillStyle::Config,
                "USB UART RX breakout (assign via USB_RX in USB & SPI)",
            ),
            23 => (
                if is_artix { "TDI" } else { "SPI MISO" },
                PinPillStyle::Config,
                if is_artix {
                    "JTAG Test Data In"
                } else {
                    "Configuration SPI MISO (assign via SPI_MISO)"
                },
            ),
            24 => (
                if is_artix { "TDO" } else { "SPI MOSI" },
                PinPillStyle::Config,
                if is_artix {
                    "JTAG Test Data Out"
                } else {
                    "Configuration SPI MOSI (assign via SPI_MOSI)"
                },
            ),
            27 => (
                if is_artix { "TCK" } else { "SPI SCK" },
                PinPillStyle::Config,
                if is_artix {
                    "JTAG Test Clock"
                } else {
                    "Configuration SPI SCK (assign via SPI_SCK)"
                },
            ),
            28 => (
                if is_artix { "TMS" } else { "SPI SS" },
                PinPillStyle::Config,
                if is_artix {
                    "JTAG Test Mode Select"
                } else {
                    "Configuration SPI SS (assign via SPI_SS)"
                },
            ),
            36 => (
                if is_artix { "PROGRAM" } else { "C_RESET" },
                PinPillStyle::Config,
                if is_artix {
                    "FPGA PROGRAM_B reconfiguration trigger"
                } else {
                    "iCE40 configuration reset"
                },
            ),
            37 => (
                "DONE",
                PinPillStyle::Config,
                "FPGA configuration DONE status",
            ),
            39 => (
                "RESET",
                PinPillStyle::Io,
                "On-board Reset breakout (assign via RESET in On-Board)",
            ),
            40 => (
                "CLOCK",
                PinPillStyle::Clock,
                "100 MHz clock breakout (assign via CLOCK in On-Board)",
            ),
            17 | 18 if is_artix => ("A1.8V", PinPillStyle::Analog, "1.8V analog supply"),
            20 if is_artix => (
                "VBSEL",
                PinPillStyle::MultiVoltage,
                "Dual-voltage bank selector (float=3.3V, 1.8V=1.8V)",
            ),
            21 if is_artix => (
                "1.8V",
                PinPillStyle::MultiVoltage,
                "1.8V reference for VBSEL",
            ),
            30 if is_artix => (
                "AV P",
                PinPillStyle::Analog,
                "Dedicated XADC analog input positive (assign via VP)",
            ),
            31 if is_artix => (
                "AV N",
                PinPillStyle::Analog,
                "Dedicated XADC analog input negative (assign via VN)",
            ),
            33 if is_artix => ("AGND", PinPillStyle::Analog, "Analog ground"),
            34 if is_artix => ("AREF", PinPillStyle::Analog, "XADC analog reference"),
            _ => ("-", PinPillStyle::NoConnect, "No connection"),
        };
        return PhysicalPinSlot {
            connector_pin: pin,
            label,
            style,
            board_pin: None,
            description,
        };
    }

    PhysicalPinSlot {
        connector_pin: pin,
        label: "-",
        style: PinPillStyle::NoConnect,
        board_pin: None,
        description: "No connection on this board",
    }
}

#[cfg(test)]
mod tests {
    use alchitry_boards::{BOARDS, Board, BoardSide};

    use super::*;

    #[test]
    fn v2_layouts_match_official_connector_pin_counts_and_gnd_positions() {
        for board in [
            Board::CuV2,
            Board::AuV2T35,
            Board::AuV2T50,
            Board::PtV2T100,
            Board::PtV2T200,
        ] {
            for converter in board.converters() {
                if converter.version == ConverterVersion::V1 {
                    continue;
                }
                let layout = build_board_connector_layout(board, converter);
                assert!(layout.is_v2);
                assert_eq!(layout.connectors.len(), 3, "{board} {}", converter.name);
                assert_eq!(layout.connectors[0].kind, PinBankKind::HeaderA);
                assert_eq!(layout.connectors[0].rows.len(), 40);
                assert_eq!(layout.connectors[1].kind, PinBankKind::HeaderB);
                assert_eq!(layout.connectors[1].rows.len(), 40);
                assert_eq!(layout.connectors[2].kind, PinBankKind::Control);
                assert_eq!(layout.connectors[2].rows.len(), 25);

                // Verify odd/even numbering and GND every 3rd row on 80-pin banks.
                for bank in &layout.connectors[..2] {
                    for (idx, row) in bank.rows.iter().enumerate() {
                        assert_eq!(row.left.connector_pin, (idx as u16) * 2 + 1);
                        assert_eq!(row.right.connector_pin, (idx as u16) * 2 + 2);
                        if idx % 3 == 0 {
                            assert_eq!(row.left.style, PinPillStyle::Ground);
                            assert_eq!(row.right.style, PinPillStyle::Ground);
                            assert!(row.left.board_pin.is_none());
                            assert!(row.right.board_pin.is_none());
                        }
                    }
                }

                // Verify Control header power & GND rails (1..=16 power, 17..=28 GND).
                let ctrl = &layout.connectors[2];
                for row in &ctrl.rows[0..8] {
                    assert_eq!(row.left.style, PinPillStyle::Power3v3);
                    assert_eq!(row.right.style, PinPillStyle::PowerVdd);
                }
                for row in &ctrl.rows[8..14] {
                    assert_eq!(row.left.style, PinPillStyle::Ground);
                    assert_eq!(row.right.style, PinPillStyle::Ground);
                }
            }
        }
    }

    #[test]
    fn v2_board_specific_capabilities_match_reference() {
        // Cu V2: Bank A 41/42/47/48 GBIN, Bank B 33 SDA / 34 CBSEL0 / 40 NC / 45..78 NC.
        let cu_conv = Board::CuV2.converters()[0];
        let cu = build_board_connector_layout(Board::CuV2, cu_conv);
        assert_eq!(cu.connectors[0].rows[20].left.label, "IO - GBIN"); // A41
        assert_eq!(cu.connectors[0].rows[20].right.label, "IO - GBIN"); // A42
        assert_eq!(cu.connectors[1].rows[16].left.label, "IO - SDA"); // B33
        assert_eq!(
            cu.connectors[1].rows[16].right.style,
            PinPillStyle::IoConfig
        ); // B34 CBSEL0
        assert_eq!(
            cu.connectors[1].rows[19].right.style,
            PinPillStyle::NoConnect
        ); // B40
        assert_eq!(
            cu.connectors[2].rows[14].left.board_pin.as_deref(),
            Some("LED0")
        ); // Ctrl 29
        assert_eq!(
            cu.connectors[2].rows[14].right.board_pin.as_deref(),
            Some("LED4")
        ); // Ctrl 30

        // Au V2: Bank A 39 MRCC / 57 DiffAnalog, Bank B 46 1.35V / 51 MV, Control 38 VBSEL A.
        let au_conv = Board::AuV2T35.converters()[0];
        let au = build_board_connector_layout(Board::AuV2T35, au_conv);
        assert_eq!(au.connectors[0].rows[19].left.label, "IO N - MRCC"); // A39
        assert_eq!(
            au.connectors[0].rows[28].left.style,
            PinPillStyle::DiffAnalog
        ); // A57
        assert_eq!(au.connectors[1].rows[22].right.label, "IO - 1.35V"); // B46
        assert_eq!(
            au.connectors[1].rows[25].left.style,
            PinPillStyle::MultiVoltage
        ); // B51
        assert_eq!(au.connectors[2].rows[18].right.label, "VBSEL A"); // Ctrl 38
        assert_eq!(
            au.connectors[2].rows[21].right.board_pin.as_deref(),
            Some("VP")
        ); // Ctrl 44

        // Pt V2 Bottom: Bank B 51..78 MGT, Control 29..36 C29..C36.
        let pt_bottom_conv = Board::PtV2T100
            .converters()
            .iter()
            .copied()
            .find(|c| c.side == BoardSide::Bottom)
            .unwrap();
        let pt_bottom = build_board_connector_layout(Board::PtV2T100, pt_bottom_conv);
        assert_eq!(
            pt_bottom.connectors[1].rows[25].left.style,
            PinPillStyle::Mgt
        ); // B51 MGT CLK0 N
        assert_eq!(pt_bottom.connectors[1].rows[28].left.label, "MGT TX0 N"); // B57
        assert_eq!(pt_bottom.connectors[1].rows[28].right.label, "MGT RX0 N"); // B58
        assert_eq!(
            pt_bottom.connectors[2].rows[14].left.board_pin.as_deref(),
            Some("C29")
        );
    }

    #[test]
    fn every_board_connector_layout_maps_only_valid_converter_pins_without_duplicates() {
        for board in BOARDS {
            for converter in board.converters() {
                let layout = build_board_connector_layout(board, converter);
                let mut seen = std::collections::HashSet::new();
                for conn in &layout.connectors {
                    for row in &conn.rows {
                        for slot in [&row.left, &row.right] {
                            if let Some(pin_name) = &slot.board_pin {
                                assert!(
                                    converter.pin(pin_name).is_some(),
                                    "{board} {} mapped unknown pin {pin_name}",
                                    converter.name
                                );
                                assert!(
                                    seen.insert(pin_name.clone()),
                                    "{board} {} duplicated pin {pin_name}",
                                    converter.name
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
