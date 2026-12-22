pub mod board_loader;
pub mod ftdi;
pub mod serial;
pub mod usb_device;

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use alchitry_boards::Board;

use crate::board::{ALL_BOARDS, BoardHardwareExt};
use crate::error::Result;
use crate::log::Log;
use crate::usb::ftdi::Ftdi;
use crate::usb::ftdi::d2xx::D2xx;
use crate::usb::ftdi::enums::PortInterfaceType;
use crate::usb::ftdi::ftdi_d2xx::FtdiD2xx;
use crate::usb::ftdi::ftdi_libusb::FtdiLibUsb;
use crate::usb::serial::{GenericSerial, SerialDevice};
use crate::usb::usb_device::{UsbDevice, UsbDeviceEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UsbBackend {
    LibUsb,
    D2xx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct D2xxDeviceEntry {
    pub board: Option<Board>,
    pub device_index: usize,
}

pub fn has_d2xx() -> bool {
    static HAS_D2XX: OnceLock<bool> = OnceLock::new();
    *HAS_D2XX.get_or_init(|| D2xx::get_device_count().is_ok())
}

pub fn has_libusb() -> bool {
    usb_device::has_libusb()
}

pub const fn preferred_backend_for(
    is_windows: bool,
    has_d2xx: bool,
    has_libusb: bool,
) -> UsbBackend {
    if is_windows {
        if has_d2xx {
            UsbBackend::D2xx
        } else {
            UsbBackend::LibUsb
        }
    } else if has_libusb {
        UsbBackend::LibUsb
    } else {
        UsbBackend::D2xx
    }
}

pub fn preferred_backend() -> UsbBackend {
    preferred_backend_for(cfg!(target_os = "windows"), has_d2xx(), has_libusb())
}

pub fn match_d2xx_description(desc: &str, serial_descriptor: bool) -> Option<Board> {
    let (product, channel) = desc.rsplit_once(' ')?;
    let mut chars = channel.chars();
    let last_char = chars.next()?;
    if chars.next().is_some() || !last_char.is_ascii() {
        return None;
    }

    for board in ALL_BOARDS {
        let usb_descriptor = if serial_descriptor {
            board.serial_usb_descriptor()
        } else {
            board.usb_descriptor()
        };
        if usb_descriptor.d2xx_interface.letter_matches(last_char)
            && board.usb_descriptor().product == Some(product)
        {
            return Some(board);
        }
    }
    None
}

pub struct UsbUtil;

impl UsbUtil {
    pub fn lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    pub fn has_d2xx() -> bool {
        has_d2xx()
    }

    pub fn has_libusb() -> bool {
        has_libusb()
    }

    pub fn preferred_backend() -> UsbBackend {
        preferred_backend()
    }

    pub fn detect_attached_boards() -> HashMap<Option<Board>, usize> {
        Self::detect_attached_boards_with_backend(preferred_backend())
    }

    pub fn detect_attached_boards_with_backend(
        backend: UsbBackend,
    ) -> HashMap<Option<Board>, usize> {
        match Self::try_detect_attached_boards_with_backend(backend) {
            Ok(map) => map,
            Err(err) => {
                Log::error(err.to_string());
                HashMap::new()
            }
        }
    }

    pub fn try_detect_attached_boards() -> Result<HashMap<Option<Board>, usize>> {
        Self::try_detect_attached_boards_with_backend(preferred_backend())
    }

    pub fn try_detect_attached_boards_with_backend(
        backend: UsbBackend,
    ) -> Result<HashMap<Option<Board>, usize>> {
        let detected: Vec<Option<Board>> = match backend {
            UsbBackend::D2xx => Self::find_all_d2xx_devices(false)?
                .into_iter()
                .map(|d| d.board)
                .collect(),
            UsbBackend::LibUsb => UsbDevice::usb_find_all_boards(false)?
                .into_iter()
                .map(|d| d.board)
                .collect(),
        };

        let mut map = HashMap::new();
        for board in detected {
            *map.entry(board).or_insert(0) += 1;
        }
        Ok(map)
    }

    fn find_all_d2xx_devices(serial_descriptor: bool) -> Result<Vec<D2xxDeviceEntry>> {
        if !has_d2xx() {
            return Ok(Vec::new());
        }
        let devices = D2xx::find_devices()?;
        Ok(devices
            .into_iter()
            .enumerate()
            .map(|(index, d)| D2xxDeviceEntry {
                board: match_d2xx_description(&d.description, serial_descriptor),
                device_index: index,
            })
            .collect())
    }

    fn find_d2xx_device(
        board: Option<Board>,
        device_index: usize,
        serial_descriptor: bool,
    ) -> Result<Option<usize>> {
        if !has_d2xx() {
            return Ok(None);
        }
        let all = Self::find_all_d2xx_devices(serial_descriptor)?;
        Ok(all
            .into_iter()
            .filter(|entry| entry.board == board)
            .nth(device_index)
            .map(|entry| entry.device_index))
    }

    fn find_libusb_device(
        board: Option<Board>,
        device_index: usize,
    ) -> Result<Option<UsbDeviceEntry>> {
        let devs = UsbDevice::usb_find_all_boards(false)?;
        Ok(devs
            .into_iter()
            .filter(|entry| entry.board == board)
            .nth(device_index))
    }

    pub fn open_ftdi_device(
        board: Option<Board>,
        device_index: usize,
    ) -> Result<Option<Box<dyn Ftdi>>> {
        Self::open_ftdi_device_with_backend(board, device_index, preferred_backend())
    }

    pub fn open_ftdi_device_with_backend(
        board: Option<Board>,
        device_index: usize,
        backend: UsbBackend,
    ) -> Result<Option<Box<dyn Ftdi>>> {
        match backend {
            UsbBackend::LibUsb => {
                let Some(entry) = Self::find_libusb_device(board, device_index)? else {
                    return Ok(None);
                };
                let iface = board
                    .map(|b| b.usb_descriptor().d2xx_interface)
                    .unwrap_or(PortInterfaceType::InterfaceA);
                let ftdi = FtdiLibUsb::open(&entry.device, iface)?;
                Ok(Some(Box::new(ftdi)))
            }
            UsbBackend::D2xx => {
                let Some(dev_index) = Self::find_d2xx_device(board, device_index, false)? else {
                    return Ok(None);
                };
                let handle = D2xx::open_by_index(dev_index as u32)?;
                let ftdi = FtdiD2xx::new(handle)?;
                Ok(Some(Box::new(ftdi)))
            }
        }
    }

    pub fn open_serial(board: Board, device_index: usize) -> Result<Option<Box<dyn SerialDevice>>> {
        Self::open_serial_with_backend(board, device_index, preferred_backend())
    }

    pub fn open_serial_with_backend(
        board: Board,
        device_index: usize,
        backend: UsbBackend,
    ) -> Result<Option<Box<dyn SerialDevice>>> {
        match backend {
            UsbBackend::LibUsb => {
                let Some(entry) = Self::find_libusb_device(Some(board), device_index)? else {
                    Log::error(format!("Failed to get device: {:?}[{device_index}]", board));
                    return Ok(None);
                };
                let iface = board.serial_usb_descriptor().d2xx_interface;
                let dev = FtdiLibUsb::open(&entry.device, iface)?;
                Ok(Some(Box::new(dev)))
            }
            UsbBackend::D2xx => {
                let Some(dev_index) = Self::find_d2xx_device(Some(board), device_index, true)?
                else {
                    return Ok(None);
                };
                let handle = D2xx::open_by_index(dev_index as u32)?;
                if cfg!(target_os = "windows") {
                    let com_port = D2xx::get_com_port_number(&handle)?;
                    D2xx::close(handle)?;
                    if com_port < 0 {
                        Log::error("No COM port associated with D2XX device");
                        return Ok(None);
                    }
                    let port_name = format!("COM{com_port}");
                    match GenericSerial::open(&port_name) {
                        Ok(serial) => Ok(Some(Box::new(serial))),
                        Err(err) => {
                            Log::error(format!(
                                "Failed to open generic serial port: {port_name}: {err}"
                            ));
                            Ok(None)
                        }
                    }
                } else {
                    let dev = FtdiD2xx::new(handle)?;
                    Ok(Some(Box::new(dev)))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use alchitry_boards::Board;

    use super::match_d2xx_description;

    #[test]
    fn match_d2xx_description_handles_utf8_and_separator_edge_cases() {
        // Multi-byte UTF-8 before ASCII channel letter must not panic on char boundary slicing.
        assert_eq!(match_d2xx_description("éA", false), None);
        assert_eq!(match_d2xx_description("Alchitry Au é", false), None);
        assert_eq!(match_d2xx_description("Alchitry Au\u{00A0}A", false), None);

        // Missing space separator before channel letter must be rejected.
        assert_eq!(match_d2xx_description("Alchitry AuXA", false), None);
        assert_eq!(match_d2xx_description("Alchitry Au-A", false), None);
        assert_eq!(match_d2xx_description("Alchitry Au AB", false), None);
        assert_eq!(match_d2xx_description("Alchitry Au ", false), None);
        assert_eq!(match_d2xx_description(" A", false), None);

        // Valid descriptions match expected board and channel.
        assert_eq!(
            match_d2xx_description("Alchitry Au A", false),
            Some(Board::Au)
        );
        assert_eq!(
            match_d2xx_description("Alchitry Au B", true),
            Some(Board::Au)
        );
        assert_eq!(
            match_d2xx_description("Alchitry Au V2 A", false),
            Some(Board::AuV2T35)
        );
    }
}
