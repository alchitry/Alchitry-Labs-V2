#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BitMode {
    Reset = 0x00,
    Bitbang = 0x01,
    Mpsse = 0x02,
    Syncbb = 0x04,
    Mcu = 0x08,
    Opto = 0x10,
    Cbus = 0x20,
    Syncff = 0x40,
    Ft1284 = 0x80,
}

impl BitMode {
    pub const fn mask(self) -> u8 {
        self as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ChipType {
    Am = 0,
    Bm = 1,
    Ft2232c = 2,
    R = 3,
    Ft2232h = 4,
    Ft4232h = 5,
    Ft232h = 6,
    Ft230x = 7,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DetachMode {
    AutoDetachSioModule,
    DontDetachSioModule,
    AutoDetachReattachSioModule,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FlashCommand {
    /// Write Enable
    We = 0x06,
    /// Volatile SR Write Enable
    Srwe = 0x50,
    /// Write Disable
    Wd = 0x04,
    /// Release Power-Down, returns Device ID
    Rpd = 0xAB,
    /// Read Manufacturer/Device ID
    Mfgid = 0x90,
    /// Read JEDEC ID
    Jedecid = 0x9F,
    /// Read Unique ID
    Uid = 0x4B,
    /// Read Data
    Rd = 0x03,
    /// Fast Read
    Fr = 0x0B,
    /// Page Program
    Pp = 0x02,
    /// Sector Erase 4kb
    Se = 0x20,
    /// Block Erase 32kb
    Be32 = 0x52,
    /// Block Erase 64kb
    Be64 = 0xD8,
    /// Chip Erase
    Ce = 0xC7,
    /// Read Status Register 1
    Rsr1 = 0x05,
    /// Write Status Register 1
    Wsr1 = 0x01,
    /// Read Status Register 2
    Rsr2 = 0x35,
    /// Write Status Register 2
    Wsr2 = 0x31,
    /// Read Status Register 3
    Rsr3 = 0x15,
    /// Write Status Register 3
    Wsr3 = 0x11,
    /// Read SFDP Register
    Rsfdp = 0x5A,
    /// Erase Security Register
    Esr = 0x44,
    /// Program Security Register
    Psr = 0x42,
    /// Read Security Register
    Rsr = 0x48,
    /// Global Block Lock
    Gbl = 0x7E,
    /// Global Block Unlock
    Gbu = 0x98,
    /// Read Block Lock
    Rbl = 0x3D,
    /// Read Sector Protection Registers (adesto)
    Rpr = 0x3C,
    /// Individual Block Lock
    Ibl = 0x36,
    /// Individual Block Unlock
    Ibu = 0x39,
    /// Erase / Program Suspend
    Eps = 0x75,
    /// Erase / Program Resume
    Epr = 0x7A,
    /// Power-down
    Pd = 0xB9,
    /// Enter QPI mode
    Qpi = 0x38,
    /// Enable Reset
    Ereset = 0x66,
    /// Reset Device
    Reset = 0x99,
}

impl FlashCommand {
    pub const fn command(self) -> u8 {
        self as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum FlowControl {
    DisableFlowCtrl = 0x0000,
    RtsCtsHs = 0x0100,
    DtrDsrHs = 0x0200,
    XonXoffHs = 0x0400,
}

impl FlowControl {
    pub const fn bytecode(self) -> u16 {
        self as u16
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum LineBreak {
    BreakOff = 0,
    BreakOn = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum LineDatabit {
    Bits7 = 7,
    Bits8 = 8,
}

impl LineDatabit {
    pub const fn bits(self) -> u16 {
        self as u16
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum LineParity {
    None = 0,
    Odd = 1,
    Even = 2,
    Mark = 3,
    Space = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum LineStopbit {
    StopBit1 = 0,
    StopBit15 = 1,
    StopBit2 = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MpsseCommand {
    SetbLow = 0x80,
    ReadbLow = 0x81,
    SetbHigh = 0x82,
    ReadbHigh = 0x83,
    LoopbackEn = 0x84,
    LoopbackDis = 0x85,
    SetClkDiv = 0x86,
    Flush = 0x87,
    WaitH = 0x88,
    WaitL = 0x89,
    TckX5 = 0x8A,
    TckD5 = 0x8B,
    En3phClk = 0x8C,
    Dis3phClk = 0x8D,
    ClkN = 0x8E,
    ClkN8 = 0x8F,
    CpuRs = 0x90,
    CpuRe = 0x91,
    CpuWs = 0x92,
    CpuWe = 0x93,
    ClkToH = 0x94,
    ClkToL = 0x95,
    EnAdptClk = 0x96,
    DisAdptClk = 0x97,
    Clk8ToH = 0x9C,
    Clk8ToL = 0x9D,
    Tri = 0x9E,
}

impl MpsseCommand {
    pub const fn command(self) -> u8 {
        self as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum PortInterfaceType {
    InterfaceAny = 0,
    InterfaceA = 1,
    InterfaceB = 2,
    InterfaceC = 3,
    InterfaceD = 4,
}

impl PortInterfaceType {
    pub const fn index(self) -> u16 {
        self as u16
    }

    pub const fn letter_matches(self, letter: char) -> bool {
        match self {
            Self::InterfaceAny => true,
            Self::InterfaceA => letter == 'A',
            Self::InterfaceB => letter == 'B',
            Self::InterfaceC => letter == 'C',
            Self::InterfaceD => letter == 'D',
        }
    }

    pub const fn interface_number(self) -> u8 {
        match self {
            Self::InterfaceAny | Self::InterfaceA => 0,
            Self::InterfaceB => 1,
            Self::InterfaceC => 2,
            Self::InterfaceD => 3,
        }
    }

    pub const fn in_endpoint(self) -> u8 {
        match self {
            Self::InterfaceAny | Self::InterfaceA => 0x02,
            Self::InterfaceB => 0x04,
            Self::InterfaceC => 0x06,
            Self::InterfaceD => 0x08,
        }
    }

    pub const fn out_endpoint(self) -> u8 {
        match self {
            Self::InterfaceAny | Self::InterfaceA => 0x81,
            Self::InterfaceB => 0x83,
            Self::InterfaceC => 0x84,
            Self::InterfaceD => 0x87,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum EepromValue {
    VendorId = 0,
    ProductId = 1,
    SelfPowered = 2,
    RemoteWakeup = 3,
    IsNotPnp = 4,
    SuspendDbus7 = 5,
    InIsIsochronous = 6,
    OutIsIsochronous = 7,
    SuspendPullDowns = 8,
    UseSerial = 9,
    UsbVersion = 10,
    UseUsbVersion = 11,
    MaxPower = 12,
    ChannelAType = 13,
    ChannelBType = 14,
    ChannelADriver = 15,
    ChannelBDriver = 16,
    CbusFunction0 = 17,
    CbusFunction1 = 18,
    CbusFunction2 = 19,
    CbusFunction3 = 20,
    CbusFunction4 = 21,
    CbusFunction5 = 22,
    CbusFunction6 = 23,
    CbusFunction7 = 24,
    CbusFunction8 = 25,
    CbusFunction9 = 26,
    HighCurrent = 27,
    HighCurrentA = 28,
    HighCurrentB = 29,
    Invert = 30,
    Group0Drive = 31,
    Group0Schmitt = 32,
    Group0Slew = 33,
    Group1Drive = 34,
    Group1Schmitt = 35,
    Group1Slew = 36,
    Group2Drive = 37,
    Group2Schmitt = 38,
    Group2Slew = 39,
    Group3Drive = 40,
    Group3Schmitt = 41,
    Group3Slew = 42,
    ChipSize = 43,
    ChipType = 44,
    PowerSave = 45,
    ClockPolarity = 46,
    DataOrder = 47,
    FlowControl = 48,
    ChannelCDriver = 49,
    ChannelDDriver = 50,
    ChannelARs485 = 51,
    ChannelBRs485 = 52,
    ChannelCRs485 = 53,
    ChannelDRs485 = 54,
    ReleaseNumber = 55,
    ExternalOscillator = 56,
    UserDataAddr = 57,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CbusFunc {
    CbusTxden,
    CbusPwren,
    CbusRxled,
    CbusTxled,
    CbusTxrxled,
    CbusSleep,
    CbusClk48,
    CbusClk24,
    CbusClk12,
    CbusClk6,
    CbusIomode,
    CbusBbWr,
    CbusBbRd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CbushFunc {
    CbushTristate,
    CbushTxled,
    CbushRxled,
    CbushTxrxled,
    CbushPwren,
    CbushSleep,
    CbushDrive0,
    CbushDrive1,
    CbushIomode,
    CbushTxden,
    CbushClk30,
    CbushClk15,
    CbushClk7_5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CbusxFunc {
    CbusxTristate,
    CbusxTxled,
    CbusxRxled,
    CbusxTxrxled,
    CbusxPwren,
    CbusxSleep,
    CbusxDrive0,
    CbusxDrive1,
    CbusxIomode,
    CbusxTxden,
    CbusxClk24,
    CbusxClk12,
    CbusxClk6,
    CbusxBatDetect,
    CbusxBatDetectNeg,
    CbusxI2cTxe,
    CbusxI2cRxf,
    CbusxVbusSense,
    CbusxBbWr,
    CbusxBbRd,
    CbusxTimeStamp,
    CbusxAwake,
}

#[cfg(test)]
mod tests {
    use super::PortInterfaceType;

    #[test]
    fn port_interface_type_maps_indices_letters_numbers_and_endpoints() {
        assert_eq!(PortInterfaceType::InterfaceAny.index(), 0);
        assert_eq!(PortInterfaceType::InterfaceA.index(), 1);
        assert_eq!(PortInterfaceType::InterfaceB.index(), 2);
        assert_eq!(PortInterfaceType::InterfaceC.index(), 3);
        assert_eq!(PortInterfaceType::InterfaceD.index(), 4);

        assert!(PortInterfaceType::InterfaceAny.letter_matches('A'));
        assert!(PortInterfaceType::InterfaceAny.letter_matches('Z'));
        assert!(PortInterfaceType::InterfaceA.letter_matches('A'));
        assert!(!PortInterfaceType::InterfaceA.letter_matches('B'));
        assert!(PortInterfaceType::InterfaceB.letter_matches('B'));
        assert!(PortInterfaceType::InterfaceC.letter_matches('C'));
        assert!(PortInterfaceType::InterfaceD.letter_matches('D'));
        assert!(!PortInterfaceType::InterfaceD.letter_matches('C'));

        assert_eq!(PortInterfaceType::InterfaceAny.interface_number(), 0);
        assert_eq!(PortInterfaceType::InterfaceA.interface_number(), 0);
        assert_eq!(PortInterfaceType::InterfaceB.interface_number(), 1);
        assert_eq!(PortInterfaceType::InterfaceC.interface_number(), 2);
        assert_eq!(PortInterfaceType::InterfaceD.interface_number(), 3);

        assert_eq!(PortInterfaceType::InterfaceAny.in_endpoint(), 0x02);
        assert_eq!(PortInterfaceType::InterfaceA.in_endpoint(), 0x02);
        assert_eq!(PortInterfaceType::InterfaceB.in_endpoint(), 0x04);
        assert_eq!(PortInterfaceType::InterfaceC.in_endpoint(), 0x06);
        assert_eq!(PortInterfaceType::InterfaceD.in_endpoint(), 0x08);

        assert_eq!(PortInterfaceType::InterfaceAny.out_endpoint(), 0x81);
        assert_eq!(PortInterfaceType::InterfaceA.out_endpoint(), 0x81);
        assert_eq!(PortInterfaceType::InterfaceB.out_endpoint(), 0x83);
        assert_eq!(PortInterfaceType::InterfaceC.out_endpoint(), 0x84);
        assert_eq!(PortInterfaceType::InterfaceD.out_endpoint(), 0x87);
    }
}
