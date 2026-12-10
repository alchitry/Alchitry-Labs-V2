use alchitry_boards::Board;

use crate::usb::ftdi::enums::PortInterfaceType;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbDescriptor {
    pub name: &'static str,
    pub product: Option<&'static str>,
    pub d2xx_interface: PortInterfaceType,
}

impl UsbDescriptor {
    pub const fn with_interface(self, d2xx_interface: PortInterfaceType) -> Self {
        Self {
            d2xx_interface,
            ..self
        }
    }
}

/// All boards in the same detection order as Kotlin's `Board.All`.
pub const ALL_BOARDS: [Board; 8] = [
    Board::CuV2,
    Board::AuV2T35,
    Board::AuV2T50,
    Board::PtV2T100,
    Board::PtV2T200,
    Board::Au,
    Board::AuPlus,
    Board::Cu,
];

const BRIDGE_AU: &[u8] = include_bytes!("../resources/bridges/au.bin");
const BRIDGE_AU_PLUS: &[u8] = include_bytes!("../resources/bridges/au_plus.bin");
const BRIDGE_AU_V2_35T: &[u8] = include_bytes!("../resources/bridges/au_v2_35t.bin");
const BRIDGE_AU_V2_50T: &[u8] = include_bytes!("../resources/bridges/au_v2_50t.bin");
const BRIDGE_PT_V2_100T: &[u8] = include_bytes!("../resources/bridges/pt_v2_100t.bin");
const BRIDGE_PT_V2_200T: &[u8] = include_bytes!("../resources/bridges/pt_v2_200t.bin");

pub trait BoardHardwareExt {
    fn usb_descriptor(self) -> UsbDescriptor;
    fn serial_usb_descriptor(self) -> UsbDescriptor;
    fn supports_ram_loading(self) -> bool;
    fn is_xilinx(&self) -> bool;
    fn is_lattice(&self) -> bool;
    fn id_code(self) -> Option<&'static str>;
    fn bridge_file(self) -> Option<&'static str>;
    fn bridge_bytes(self) -> Option<&'static [u8]>;
}

impl BoardHardwareExt for Board {
    fn usb_descriptor(self) -> UsbDescriptor {
        match self {
            Board::PtV2T100 => UsbDescriptor {
                name: "Alchitry Pt V2",
                product: Some("Alchitry Pt V2"),
                d2xx_interface: PortInterfaceType::InterfaceA,
            },
            Board::PtV2T200 => UsbDescriptor {
                name: "Alchitry Pt V2 200T",
                product: Some("Alchitry Pt V2 200T"),
                d2xx_interface: PortInterfaceType::InterfaceA,
            },
            Board::AuV2T35 => UsbDescriptor {
                name: "Alchitry Au V2",
                product: Some("Alchitry Au V2"),
                d2xx_interface: PortInterfaceType::InterfaceA,
            },
            Board::AuV2T50 => UsbDescriptor {
                name: "Alchitry Au V2 50T",
                product: Some("Alchitry Au V2 50T"),
                d2xx_interface: PortInterfaceType::InterfaceA,
            },
            Board::CuV2 => UsbDescriptor {
                name: "Alchitry Cu V2",
                product: Some("Alchitry Cu V2"),
                d2xx_interface: PortInterfaceType::InterfaceA,
            },
            Board::Au => UsbDescriptor {
                name: "Alchitry Au",
                product: Some("Alchitry Au"),
                d2xx_interface: PortInterfaceType::InterfaceA,
            },
            Board::AuPlus => UsbDescriptor {
                name: "Alchitry Au+",
                product: Some("Alchitry Au+"),
                d2xx_interface: PortInterfaceType::InterfaceA,
            },
            Board::Cu => UsbDescriptor {
                name: "Alchitry Cu",
                product: Some("Alchitry Cu"),
                d2xx_interface: PortInterfaceType::InterfaceA,
            },
        }
    }

    fn serial_usb_descriptor(self) -> UsbDescriptor {
        self.usb_descriptor()
            .with_interface(PortInterfaceType::InterfaceB)
    }

    fn supports_ram_loading(self) -> bool {
        self.is_xilinx()
    }

    fn is_xilinx(&self) -> bool {
        !matches!(self, Board::Cu | Board::CuV2)
    }

    fn is_lattice(&self) -> bool {
        matches!(self, Board::Cu | Board::CuV2)
    }

    fn id_code(self) -> Option<&'static str> {
        match self {
            Board::PtV2T100 => Some("13631093"),
            Board::PtV2T200 => Some("13636093"),
            Board::AuV2T35 => Some("0362D093"),
            Board::AuV2T50 => Some("0362C093"),
            Board::Au => Some("0362D093"),
            Board::AuPlus => Some("13631093"),
            Board::Cu | Board::CuV2 => None,
        }
    }

    fn bridge_file(self) -> Option<&'static str> {
        match self {
            Board::PtV2T100 => Some("/bridges/pt_v2_100t.bin"),
            Board::PtV2T200 => Some("/bridges/pt_v2_200t.bin"),
            Board::AuV2T35 => Some("/bridges/au_v2_35t.bin"),
            Board::AuV2T50 => Some("/bridges/au_v2_50t.bin"),
            Board::Au => Some("/bridges/au.bin"),
            Board::AuPlus => Some("/bridges/au_plus.bin"),
            Board::Cu | Board::CuV2 => None,
        }
    }

    fn bridge_bytes(self) -> Option<&'static [u8]> {
        match self {
            Board::PtV2T100 => Some(BRIDGE_PT_V2_100T),
            Board::PtV2T200 => Some(BRIDGE_PT_V2_200T),
            Board::AuV2T35 => Some(BRIDGE_AU_V2_35T),
            Board::AuV2T50 => Some(BRIDGE_AU_V2_50T),
            Board::Au => Some(BRIDGE_AU),
            Board::AuPlus => Some(BRIDGE_AU_PLUS),
            Board::Cu | Board::CuV2 => None,
        }
    }
}
