use std::ffi::{CString, c_void};
use std::ptr;
use std::sync::OnceLock;

use libloading::Library;

use crate::error::{InterfaceError, Result};
use crate::usb::ftdi::native_loader::load_d2xx_library;

pub const FT_OK: u32 = 0;
pub const FT_INVALID_HANDLE: u32 = 1;
pub const FT_DEVICE_NOT_FOUND: u32 = 2;
pub const FT_DEVICE_NOT_OPENED: u32 = 3;
pub const FT_IO_ERROR: u32 = 4;
pub const FT_INSUFFICIENT_RESOURCES: u32 = 5;
pub const FT_INVALID_PARAMETER: u32 = 6;
pub const FT_INVALID_BAUD_RATE: u32 = 7;
pub const FT_DEVICE_NOT_OPENED_FOR_ERASE: u32 = 8;
pub const FT_DEVICE_NOT_OPENED_FOR_WRITE: u32 = 9;
pub const FT_FAILED_TO_WRITE_DEVICE: u32 = 10;
pub const FT_EEPROM_READ_FAILED: u32 = 11;
pub const FT_EEPROM_WRITE_FAILED: u32 = 12;
pub const FT_EEPROM_ERASE_FAILED: u32 = 13;
pub const FT_EEPROM_NOT_PRESENT: u32 = 14;
pub const FT_EEPROM_NOT_PROGRAMMED: u32 = 15;
pub const FT_INVALID_ARGS: u32 = 16;
pub const FT_NOT_SUPPORTED: u32 = 17;
pub const FT_OTHER_ERROR: u32 = 18;

// Open flags
pub const FT_OPEN_BY_SERIAL_NUMBER: u32 = 1;
pub const FT_OPEN_BY_DESCRIPTION: u32 = 2;
pub const FT_OPEN_BY_LOCATION: u32 = 4;

// Parity
pub const FT_PARITY_NONE: u8 = 0;
pub const FT_PARITY_ODD: u8 = 1;
pub const FT_PARITY_EVEN: u8 = 2;
pub const FT_PARITY_MARK: u8 = 3;
pub const FT_PARITY_SPACE: u8 = 4;

// Flow control
pub const FT_FLOW_NONE: u16 = 0x0000;
pub const FT_FLOW_RTS_CTS: u16 = 0x0100;
pub const FT_FLOW_DTR_DSR: u16 = 0x0200;
pub const FT_FLOW_XON_XOFF: u16 = 0x0400;

// Purge flags
pub const FT_PURGE_RX: u32 = 1;
pub const FT_PURGE_TX: u32 = 2;

// Bit modes
pub const FT_BITMODE_RESET: u8 = 0x00;
pub const FT_BITMODE_ASYNC_BITBANG: u8 = 0x01;
pub const FT_BITMODE_MPSSE: u8 = 0x02;
pub const FT_BITMODE_SYNC_BITBANG: u8 = 0x04;
pub const FT_BITMODE_MCU_HOST: u8 = 0x08;
pub const FT_BITMODE_FAST_SERIAL: u8 = 0x10;
pub const FT_BITMODE_CBUS_BITBANG: u8 = 0x20;
pub const FT_BITMODE_SYNC_FIFO: u8 = 0x40;

pub type FtHandle = *mut c_void;

#[derive(Debug)]
pub struct D2xxHandle(FtHandle);

unsafe impl Send for D2xxHandle {}

impl D2xxHandle {
    pub fn as_raw(&self) -> FtHandle {
        self.0
    }
}

impl Drop for D2xxHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            if let Ok(api) = api() {
                unsafe {
                    (api.close)(self.0);
                }
            }
            self.0 = ptr::null_mut();
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FtDeviceListInfoNode {
    pub flags: u32,
    pub dev_type: u32,
    pub id: u32,
    pub loc_id: u32,
    pub serial_number: [u8; 16],
    pub description: [u8; 64],
    pub ft_handle: FtHandle,
}

impl Default for FtDeviceListInfoNode {
    fn default() -> Self {
        Self {
            flags: 0,
            dev_type: 0,
            id: 0,
            loc_id: 0,
            serial_number: [0; 16],
            description: [0; 64],
            ft_handle: ptr::null_mut(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct D2xxDeviceInfo {
    pub flags: u32,
    pub dev_type: u32,
    pub id: u32,
    pub loc_id: u32,
    pub serial_number: String,
    pub description: String,
}

type FnCreateDeviceInfoList = unsafe extern "system" fn(*mut u32) -> u32;
type FnGetDeviceInfoList = unsafe extern "system" fn(*mut FtDeviceListInfoNode, *mut u32) -> u32;
type FnOpen = unsafe extern "system" fn(i32, *mut FtHandle) -> u32;
type FnOpenEx = unsafe extern "system" fn(*const c_void, u32, *mut FtHandle) -> u32;
type FnClose = unsafe extern "system" fn(FtHandle) -> u32;
type FnRead = unsafe extern "system" fn(FtHandle, *mut u8, u32, *mut u32) -> u32;
type FnWrite = unsafe extern "system" fn(FtHandle, *const u8, u32, *mut u32) -> u32;
type FnSetBaudRate = unsafe extern "system" fn(FtHandle, u32) -> u32;
type FnSetDataCharacteristics = unsafe extern "system" fn(FtHandle, u8, u8, u8) -> u32;
type FnSetFlowControl = unsafe extern "system" fn(FtHandle, u16, u8, u8) -> u32;
type FnSetTimeouts = unsafe extern "system" fn(FtHandle, u32, u32) -> u32;
type FnSetDtr = unsafe extern "system" fn(FtHandle) -> u32;
type FnClrDtr = unsafe extern "system" fn(FtHandle) -> u32;
type FnSetRts = unsafe extern "system" fn(FtHandle) -> u32;
type FnClrRts = unsafe extern "system" fn(FtHandle) -> u32;
type FnGetQueueStatus = unsafe extern "system" fn(FtHandle, *mut u32) -> u32;
type FnSetChars = unsafe extern "system" fn(FtHandle, u8, u8, u8, u8) -> u32;
type FnSetLatencyTimer = unsafe extern "system" fn(FtHandle, u8) -> u32;
type FnSetBitMode = unsafe extern "system" fn(FtHandle, u8, u8) -> u32;
type FnPurge = unsafe extern "system" fn(FtHandle, u32) -> u32;
type FnResetDevice = unsafe extern "system" fn(FtHandle) -> u32;
type FnReadEE = unsafe extern "system" fn(FtHandle, u32, *mut u16) -> u32;
type FnWriteEE = unsafe extern "system" fn(FtHandle, u32, u16) -> u32;
type FnEraseEE = unsafe extern "system" fn(FtHandle) -> u32;
type FnGetComPortNumber = unsafe extern "system" fn(FtHandle, *mut i32) -> u32;

struct D2xxApi {
    _lib: Library,
    create_device_info_list: FnCreateDeviceInfoList,
    get_device_info_list: FnGetDeviceInfoList,
    open: FnOpen,
    open_ex: FnOpenEx,
    close: FnClose,
    read: FnRead,
    write: FnWrite,
    set_baud_rate: FnSetBaudRate,
    set_data_characteristics: FnSetDataCharacteristics,
    set_flow_control: FnSetFlowControl,
    set_timeouts: FnSetTimeouts,
    set_dtr: FnSetDtr,
    clr_dtr: FnClrDtr,
    set_rts: FnSetRts,
    clr_rts: FnClrRts,
    get_queue_status: FnGetQueueStatus,
    set_chars: FnSetChars,
    set_latency_timer: FnSetLatencyTimer,
    set_bit_mode: FnSetBitMode,
    purge: FnPurge,
    reset_device: FnResetDevice,
    read_ee: FnReadEE,
    write_ee: FnWriteEE,
    erase_ee: FnEraseEE,
    get_com_port_number: FnGetComPortNumber,
}

unsafe impl Send for D2xxApi {}
unsafe impl Sync for D2xxApi {}

unsafe fn get_sym<T: Copy>(lib: &Library, name: &[u8]) -> Result<T> {
    let sym = unsafe { lib.get::<T>(name) }.map_err(|e| {
        InterfaceError::LibraryLoad(format!(
            "symbol {} not found in D2XX library: {e}",
            String::from_utf8_lossy(name).trim_end_matches('\0')
        ))
    })?;
    Ok(*sym)
}

impl D2xxApi {
    fn load() -> Result<Self> {
        let lib = load_d2xx_library()?;
        unsafe {
            Ok(Self {
                create_device_info_list: get_sym(&lib, b"FT_CreateDeviceInfoList\0")?,
                get_device_info_list: get_sym(&lib, b"FT_GetDeviceInfoList\0")?,
                open: get_sym(&lib, b"FT_Open\0")?,
                open_ex: get_sym(&lib, b"FT_OpenEx\0")?,
                close: get_sym(&lib, b"FT_Close\0")?,
                read: get_sym(&lib, b"FT_Read\0")?,
                write: get_sym(&lib, b"FT_Write\0")?,
                set_baud_rate: get_sym(&lib, b"FT_SetBaudRate\0")?,
                set_data_characteristics: get_sym(&lib, b"FT_SetDataCharacteristics\0")?,
                set_flow_control: get_sym(&lib, b"FT_SetFlowControl\0")?,
                set_timeouts: get_sym(&lib, b"FT_SetTimeouts\0")?,
                set_dtr: get_sym(&lib, b"FT_SetDtr\0")?,
                clr_dtr: get_sym(&lib, b"FT_ClrDtr\0")?,
                set_rts: get_sym(&lib, b"FT_SetRts\0")?,
                clr_rts: get_sym(&lib, b"FT_ClrRts\0")?,
                get_queue_status: get_sym(&lib, b"FT_GetQueueStatus\0")?,
                set_chars: get_sym(&lib, b"FT_SetChars\0")?,
                set_latency_timer: get_sym(&lib, b"FT_SetLatencyTimer\0")?,
                set_bit_mode: get_sym(&lib, b"FT_SetBitMode\0")?,
                purge: get_sym(&lib, b"FT_Purge\0")?,
                reset_device: get_sym(&lib, b"FT_ResetDevice\0")?,
                read_ee: get_sym(&lib, b"FT_ReadEE\0")?,
                write_ee: get_sym(&lib, b"FT_WriteEE\0")?,
                erase_ee: get_sym(&lib, b"FT_EraseEE\0")?,
                get_com_port_number: get_sym(&lib, b"FT_GetComPortNumber\0")?,
                _lib: lib,
            })
        }
    }
}

fn api() -> Result<&'static D2xxApi> {
    static API: OnceLock<std::result::Result<D2xxApi, String>> = OnceLock::new();
    let res = API.get_or_init(|| D2xxApi::load().map_err(|e| e.to_string()));
    res.as_ref()
        .map_err(|msg| InterfaceError::LibraryLoad(msg.clone()))
}

fn check_status(status: u32, function: &str) -> Result<()> {
    if status == FT_OK {
        Ok(())
    } else {
        Err(InterfaceError::D2xx {
            function: function.to_owned(),
            code: status,
        })
    }
}

fn c_bytes_to_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

pub struct D2xx;

impl D2xx {
    pub fn get_device_count() -> Result<u32> {
        let api = api()?;
        let mut num_devs: u32 = 0;
        let status = unsafe { (api.create_device_info_list)(&mut num_devs) };
        check_status(status, "FT_CreateDeviceInfoList")?;
        Ok(num_devs)
    }

    pub fn find_devices() -> Result<Vec<D2xxDeviceInfo>> {
        let api = api()?;
        let mut num_devs: u32 = 0;
        let status = unsafe { (api.create_device_info_list)(&mut num_devs) };
        check_status(status, "FT_CreateDeviceInfoList")?;
        if num_devs == 0 {
            return Ok(Vec::new());
        }

        let mut nodes = vec![FtDeviceListInfoNode::default(); num_devs as usize];
        let status = unsafe { (api.get_device_info_list)(nodes.as_mut_ptr(), &mut num_devs) };
        check_status(status, "FT_GetDeviceInfoList")?;

        let count = (num_devs as usize).min(nodes.len());
        Ok(nodes[..count]
            .iter()
            .map(|node| D2xxDeviceInfo {
                flags: node.flags,
                dev_type: node.dev_type,
                id: node.id,
                loc_id: node.loc_id,
                serial_number: c_bytes_to_string(&node.serial_number),
                description: c_bytes_to_string(&node.description),
            })
            .collect())
    }

    pub fn open_by_index(device_index: u32) -> Result<D2xxHandle> {
        let api = api()?;
        let mut handle: FtHandle = ptr::null_mut();
        let status = unsafe { (api.open)(device_index as i32, &mut handle) };
        check_status(status, "FT_Open")?;
        Ok(D2xxHandle(handle))
    }

    pub fn open_by_serial(serial: &str) -> Result<D2xxHandle> {
        let api = api()?;
        let cstr = CString::new(serial)
            .map_err(|_| InterfaceError::InvalidArgument("serial contains NUL byte".into()))?;
        let mut handle: FtHandle = ptr::null_mut();
        let status = unsafe {
            (api.open_ex)(
                cstr.as_ptr().cast::<c_void>(),
                FT_OPEN_BY_SERIAL_NUMBER,
                &mut handle,
            )
        };
        check_status(status, "FT_OpenEx")?;
        Ok(D2xxHandle(handle))
    }

    pub fn open_by_description(description: &str) -> Result<D2xxHandle> {
        let api = api()?;
        let cstr = CString::new(description)
            .map_err(|_| InterfaceError::InvalidArgument("description contains NUL byte".into()))?;
        let mut handle: FtHandle = ptr::null_mut();
        let status = unsafe {
            (api.open_ex)(
                cstr.as_ptr().cast::<c_void>(),
                FT_OPEN_BY_DESCRIPTION,
                &mut handle,
            )
        };
        check_status(status, "FT_OpenEx")?;
        Ok(D2xxHandle(handle))
    }

    pub fn close(mut handle: D2xxHandle) -> Result<()> {
        let raw = std::mem::replace(&mut handle.0, ptr::null_mut());
        if raw.is_null() {
            return Ok(());
        }
        let api = api()?;
        let status = unsafe { (api.close)(raw) };
        check_status(status, "FT_Close")
    }

    pub fn get_com_port_number(handle: &D2xxHandle) -> Result<i32> {
        let api = api()?;
        let mut port: i32 = -1;
        let status = unsafe { (api.get_com_port_number)(handle.0, &mut port) };
        check_status(status, "FT_GetComPortNumber")?;
        Ok(port)
    }

    pub fn set_data_characteristics(
        handle: &D2xxHandle,
        word_length: u8,
        stop_bits: u8,
        parity: u8,
    ) -> Result<()> {
        let api = api()?;
        let status =
            unsafe { (api.set_data_characteristics)(handle.0, word_length, stop_bits, parity) };
        check_status(status, "FT_SetDataCharacteristics")
    }

    pub fn set_flow_control(
        handle: &D2xxHandle,
        flow_control: u16,
        xon: u8,
        xoff: u8,
    ) -> Result<()> {
        let api = api()?;
        let status = unsafe { (api.set_flow_control)(handle.0, flow_control, xon, xoff) };
        check_status(status, "FT_SetFlowControl")
    }

    pub fn set_timeouts(handle: &D2xxHandle, read_timeout: u32, write_timeout: u32) -> Result<()> {
        let api = api()?;
        let status = unsafe { (api.set_timeouts)(handle.0, read_timeout, write_timeout) };
        check_status(status, "FT_SetTimeouts")
    }

    pub fn reset_device(handle: &D2xxHandle) -> Result<()> {
        let api = api()?;
        let status = unsafe { (api.reset_device)(handle.0) };
        check_status(status, "FT_ResetDevice")
    }

    pub fn set_chars(
        handle: &D2xxHandle,
        event_char: u8,
        event_char_enabled: u8,
        error_char: u8,
        error_char_enabled: u8,
    ) -> Result<()> {
        let api = api()?;
        let status = unsafe {
            (api.set_chars)(
                handle.0,
                event_char,
                event_char_enabled,
                error_char,
                error_char_enabled,
            )
        };
        check_status(status, "FT_SetChars")
    }

    pub fn set_latency_timer(handle: &D2xxHandle, latency: u8) -> Result<()> {
        let api = api()?;
        let status = unsafe { (api.set_latency_timer)(handle.0, latency) };
        check_status(status, "FT_SetLatencyTimer")
    }

    pub fn set_bit_mode(handle: &D2xxHandle, mask: u8, mode: u8) -> Result<()> {
        let api = api()?;
        let status = unsafe { (api.set_bit_mode)(handle.0, mask, mode) };
        check_status(status, "FT_SetBitMode")
    }

    pub fn purge(handle: &D2xxHandle, mask: u32) -> Result<()> {
        let api = api()?;
        let status = unsafe { (api.purge)(handle.0, mask) };
        check_status(status, "FT_Purge")
    }

    pub fn set_baud_rate(handle: &D2xxHandle, baud_rate: u32) -> Result<()> {
        let api = api()?;
        let status = unsafe { (api.set_baud_rate)(handle.0, baud_rate) };
        check_status(status, "FT_SetBaudRate")
    }

    pub fn set_dtr(handle: &D2xxHandle, enabled: bool) -> Result<()> {
        let api = api()?;
        if enabled {
            let status = unsafe { (api.set_dtr)(handle.0) };
            check_status(status, "FT_SetDtr")
        } else {
            let status = unsafe { (api.clr_dtr)(handle.0) };
            check_status(status, "FT_ClrDtr")
        }
    }

    pub fn set_rts(handle: &D2xxHandle, enabled: bool) -> Result<()> {
        let api = api()?;
        if enabled {
            let status = unsafe { (api.set_rts)(handle.0) };
            check_status(status, "FT_SetRts")
        } else {
            let status = unsafe { (api.clr_rts)(handle.0) };
            check_status(status, "FT_ClrRts")
        }
    }

    pub fn get_queue_status(handle: &D2xxHandle) -> Result<u32> {
        let api = api()?;
        let mut rx_bytes: u32 = 0;
        let status = unsafe { (api.get_queue_status)(handle.0, &mut rx_bytes) };
        check_status(status, "FT_GetQueueStatus")?;
        Ok(rx_bytes)
    }

    pub fn write(handle: &D2xxHandle, data: &[u8]) -> Result<usize> {
        let api = api()?;
        let mut bytes_written: u32 = 0;
        let len = u32::try_from(data.len())
            .map_err(|_| InterfaceError::InvalidArgument("write buffer exceeds u32::MAX".into()))?;
        let status = unsafe { (api.write)(handle.0, data.as_ptr(), len, &mut bytes_written) };
        check_status(status, "FT_Write")?;
        Ok(bytes_written as usize)
    }

    pub fn read(handle: &D2xxHandle, buffer: &mut [u8]) -> Result<usize> {
        let api = api()?;
        let mut bytes_read: u32 = 0;
        let len = u32::try_from(buffer.len())
            .map_err(|_| InterfaceError::InvalidArgument("read buffer exceeds u32::MAX".into()))?;
        let status = unsafe { (api.read)(handle.0, buffer.as_mut_ptr(), len, &mut bytes_read) };
        check_status(status, "FT_Read")?;
        Ok(bytes_read as usize)
    }

    pub fn read_ee(handle: &D2xxHandle, word_offset: u32) -> Result<u16> {
        let api = api()?;
        let mut value: u16 = 0;
        let status = unsafe { (api.read_ee)(handle.0, word_offset, &mut value) };
        check_status(status, "FT_ReadEE")?;
        Ok(value)
    }

    pub fn write_ee(handle: &D2xxHandle, word_offset: u32, value: u16) -> Result<()> {
        let api = api()?;
        let status = unsafe { (api.write_ee)(handle.0, word_offset, value) };
        check_status(status, "FT_WriteEE")
    }

    pub fn erase_ee(handle: &D2xxHandle) -> Result<()> {
        let api = api()?;
        let status = unsafe { (api.erase_ee)(handle.0) };
        check_status(status, "FT_EraseEE")
    }
}
