pub mod alchitry_ft;
pub mod bitstream;
pub mod board;
pub mod debugger;
pub mod error;
pub mod log;
pub mod register_interface;
pub mod usb;

pub use alchitry_boards::{BOARDS, Board, FpgaFamily};
pub use alchitry_ft::{AlchitryFt, FtType};
pub use bitstream::{
    ParsedBitFile, PreparedBitstream, XilinxBitHeader, bit_part_matches_board, is_bit_path,
    is_xilinx_bit, normalize_xilinx_part, parse_xilinx_bit, prepare_bitstream,
};
pub use board::{ALL_BOARDS, BoardHardwareExt, UsbDescriptor};
pub use error::{D2xxStatus, D3xxStatus, InterfaceError, Result};
pub use log::{
    LoadStage, Log, LogListener, NoopLogger, ProgressBarHandle, StdoutLogger, log_listener,
    set_log_listener,
};
pub use register_interface::{
    MAX_BURST_COUNT, chunk_range, encode_burst_read_request, encode_read_request,
    encode_write_request, group_contiguous_ranges, read_register, read_registers, write_register,
};
pub use usb::board_loader::{
    BoardLoader, create_loader, erase, erase_with_backend, load_bytes, load_bytes_with_backend,
    load_file, load_file_with_backend,
};
pub use usb::ftdi::Ftdi;
pub use usb::ftdi::d2xx::{D2xx, D2xxDeviceInfo, D2xxHandle};
pub use usb::ftdi::d3xx::{D3xx, D3xxConnection, D3xxDeviceInfo, OverlappedContext};
pub use usb::ftdi::eeprom::{
    generate_eeprom, generate_eeprom_for_board, generate_random_serial,
    generate_random_serial_with_rng,
};
pub use usb::ftdi::enums::{
    BitMode, CbusFunc, CbushFunc, CbusxFunc, ChipType, DetachMode, EepromValue, FlashCommand,
    FlowControl, LineBreak, LineDatabit, LineParity, LineStopbit, MpsseCommand, PortInterfaceType,
};
pub use usb::ftdi::ftdi_d2xx::FtdiD2xx;
pub use usb::ftdi::ftdi_libusb::FtdiLibUsb;
pub use usb::ftdi::jtag::Jtag;
pub use usb::ftdi::jtag_state::{JtagState, Transitions};
pub use usb::ftdi::lattice_spi::LatticeSpi;
pub use usb::ftdi::mpsse::Mpsse;
pub use usb::ftdi::xilinx_jtag::{Instruction as XilinxInstruction, XilinxJtag};
pub use usb::serial::{GenericSerial, SerialDevice};
pub use usb::usb_device::{UsbDevice, UsbDeviceEntry};
pub use usb::{
    D2xxDeviceEntry, UsbBackend, UsbUtil, has_d2xx, has_libusb, match_d2xx_description,
    preferred_backend, preferred_backend_for,
};
