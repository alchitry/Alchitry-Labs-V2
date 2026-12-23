use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use libloading::Library;

use crate::error::{D3xxStatus, InterfaceError, Result};
use crate::log::Log;
use crate::usb::ftdi::native_loader::load_d3xx_library;

// Create flags
pub const FT_OPEN_BY_SERIAL_NUMBER: u32 = 0x0000_0001;
pub const FT_OPEN_BY_DESCRIPTION: u32 = 0x0000_0002;
pub const FT_OPEN_BY_LOCATION: u32 = 0x0000_0004;
pub const FT_OPEN_BY_GUID: u32 = 0x0000_0008;
pub const FT_OPEN_BY_INDEX: u32 = 0x0000_0010;

// ListDevices flags
pub const FT_LIST_ALL: u32 = 0x2000_0000;
pub const FT_LIST_BY_INDEX: u32 = 0x4000_0000;
pub const FT_LIST_NUMBER_ONLY: u32 = 0x8000_0000;

// GPIO
pub const FT_GPIO_DIRECTION_IN: u32 = 0;
pub const FT_GPIO_DIRECTION_OUT: u32 = 1;
pub const FT_GPIO_VALUE_LOW: u32 = 0;
pub const FT_GPIO_VALUE_HIGH: u32 = 1;
pub const FT_GPIO_0: u32 = 0;
pub const FT_GPIO_1: u32 = 1;

// FT_STATUS
pub const FT_OK: u32 = 0;
pub const FT_TIMEOUT: u32 = 19;
pub const FT_IO_PENDING: u32 = 24;
pub const FT_IO_INCOMPLETE: u32 = 25;

// FT_DEVICE
pub const FT_DEVICE_UNKNOWN: u32 = 3;
pub const FT_DEVICE_600: u32 = 600;
pub const FT_DEVICE_601: u32 = 601;
pub const FT_DEVICE_602: u32 = 602;
pub const FT_DEVICE_603: u32 = 603;

// FT_FLAGS
pub const FT_FLAGS_OPENED: u32 = 1;
pub const FT_FLAGS_HISPEED: u32 = 2;
pub const FT_FLAGS_SUPERSPEED: u32 = 4;

// CONFIGURATION
pub const CONFIGURATION_FIFO_CLK_100: u8 = 0;
pub const CONFIGURATION_FIFO_CLK_66: u8 = 1;
pub const CONFIGURATION_FIFO_CLK_50: u8 = 2;
pub const CONFIGURATION_FIFO_CLK_40: u8 = 3;

pub const CONFIGURATION_FIFO_MODE_245: u8 = 0;
pub const CONFIGURATION_FIFO_MODE_600: u8 = 1;

pub const CONFIGURATION_CHANNEL_CONFIG_4: u8 = 0;
pub const CONFIGURATION_CHANNEL_CONFIG_2: u8 = 1;
pub const CONFIGURATION_CHANNEL_CONFIG_1: u8 = 2;
pub const CONFIGURATION_CHANNEL_CONFIG_1_OUTPIPE: u8 = 3;
pub const CONFIGURATION_CHANNEL_CONFIG_1_INPIPE: u8 = 4;

pub const CONFIGURATION_OPTIONAL_FEATURE_DISABLEALL: u16 = 0;
pub const CONFIGURATION_OPTIONAL_FEATURE_DISABLECANCELSESSIONUNDERRUN: u16 = 0x1 << 1;
pub const CONFIGURATION_OPTIONAL_FEATURE_ENABLENOTIFICATIONMESSAGE_INCHALL: u16 = 0xF << 2;
pub const CONFIGURATION_OPTIONAL_FEATURE_DISABLEUNDERRUN_INCHALL: u16 = 0xF << 6;

// Pipe direction
pub const FT_PIPE_DIR_IN: usize = 0;
pub const FT_PIPE_DIR_OUT: usize = 1;
pub const FT_PIPE_DIR_COUNT: usize = 2;

pub type FtHandle = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FtPipeTransferConf {
    pub f_pipe_not_used: i32,
    pub f_non_thread_safe_transfer: i32,
    pub b_urb_count: u8,
    pub w_urb_buffer_count: u16,
    pub dw_urb_buffer_size: u32,
    pub dw_streaming_size: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FtTransferConf {
    pub w_struct_size: u16,
    pub pipe: [FtPipeTransferConf; FT_PIPE_DIR_COUNT],
    pub f_stop_reading_on_urb_underrun: i32,
    pub f_bit_bang_mode: i32,
    pub f_keep_device_side_buffer_after_reopen: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FtDeviceListInfoNode {
    pub flags: u32,
    pub dev_type: u32,
    pub id: u32,
    pub loc_id: u32,
    pub serial_number: [u8; 16],
    pub description: [u8; 32],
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
            description: [0; 32],
            ft_handle: ptr::null_mut(),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct FtDeviceDescriptor {
    pub b_length: u8,
    pub b_descriptor_type: u8,
    pub bcd_usb: u16,
    pub b_device_class: u8,
    pub b_device_sub_class: u8,
    pub b_device_protocol: u8,
    pub b_max_packet_size0: u8,
    pub id_vendor: u16,
    pub id_product: u16,
    pub bcd_device: u16,
    pub i_manufacturer: u8,
    pub i_product: u8,
    pub i_serial_number: u8,
    pub b_num_configurations: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct FtConfigurationDescriptor {
    pub b_length: u8,
    pub b_descriptor_type: u8,
    pub w_total_length: u16,
    pub b_num_interfaces: u8,
    pub b_configuration_value: u8,
    pub i_configuration: u8,
    pub bm_attributes: u8,
    pub max_power: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct FtInterfaceDescriptor {
    pub b_length: u8,
    pub b_descriptor_type: u8,
    pub b_interface_number: u8,
    pub b_alternate_setting: u8,
    pub b_num_endpoints: u8,
    pub b_interface_class: u8,
    pub b_interface_sub_class: u8,
    pub b_interface_protocol: u8,
    pub i_interface: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct FtPipeInformation {
    pub pipe_type: i32,
    pub pipe_id: u8,
    pub maximum_packet_size: u16,
    pub interval: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct FtSetupPacket {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Ft60xConfiguration {
    pub vendor_id: u16,
    pub product_id: u16,
    pub string_descriptors: [u8; 128],
    pub b_interval: u8,
    pub power_attributes: u8,
    pub power_consumption: u16,
    pub reserved2: u8,
    pub fifo_clock: u8,
    pub fifo_mode: u8,
    pub channel_config: u8,
    pub optional_feature_support: u16,
    pub battery_charging_gpio_config: u8,
    pub flash_eeprom_detection: u8,
    pub msio_control: u32,
    pub gpio_control: u32,
}

impl Default for Ft60xConfiguration {
    fn default() -> Self {
        Self {
            vendor_id: 0,
            product_id: 0,
            string_descriptors: [0; 128],
            b_interval: 0,
            power_attributes: 0,
            power_consumption: 0,
            reserved2: 0,
            fifo_clock: 0,
            fifo_mode: 0,
            channel_config: 0,
            optional_feature_support: 0,
            battery_charging_gpio_config: 0,
            flash_eeprom_detection: 0,
            msio_control: 0,
            gpio_control: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct D3xxDeviceInfo {
    pub flags: u32,
    pub dev_type: u32,
    pub id: u32,
    pub loc_id: u32,
    pub serial_number: String,
    pub description: String,
}

type FnCreate = unsafe extern "system" fn(*mut c_void, u32, *mut FtHandle) -> u32;
type FnClose = unsafe extern "system" fn(FtHandle) -> u32;
type FnGetVidPid = unsafe extern "system" fn(FtHandle, *mut u16, *mut u16) -> u32;

#[cfg(target_os = "windows")]
type FnPipeIo = unsafe extern "system" fn(FtHandle, u8, *mut u8, u32, *mut u32, *mut c_void) -> u32;
#[cfg(not(target_os = "windows"))]
type FnPipeIo = unsafe extern "system" fn(FtHandle, u8, *mut u8, u32, *mut u32, u32) -> u32;

#[cfg(target_os = "windows")]
type FnPipeWrite =
    unsafe extern "system" fn(FtHandle, u8, *const u8, u32, *mut u32, *mut c_void) -> u32;
#[cfg(not(target_os = "windows"))]
type FnPipeWrite = unsafe extern "system" fn(FtHandle, u8, *const u8, u32, *mut u32, u32) -> u32;

type FnGetOverlappedResult = unsafe extern "system" fn(FtHandle, *mut c_void, *mut u32, i32) -> u32;
type FnInitializeOverlapped = unsafe extern "system" fn(FtHandle, *mut c_void) -> u32;
type FnReleaseOverlapped = unsafe extern "system" fn(FtHandle, *mut c_void) -> u32;
type FnSetStreamPipe = unsafe extern "system" fn(FtHandle, i32, i32, u8, u32) -> u32;
type FnClearStreamPipe = unsafe extern "system" fn(FtHandle, i32, i32, u8) -> u32;
type FnFlushPipe = unsafe extern "system" fn(FtHandle, u8) -> u32;
type FnAbortPipe = unsafe extern "system" fn(FtHandle, u8) -> u32;
type FnGetDeviceDescriptor = unsafe extern "system" fn(FtHandle, *mut FtDeviceDescriptor) -> u32;
type FnGetConfigurationDescriptor =
    unsafe extern "system" fn(FtHandle, *mut FtConfigurationDescriptor) -> u32;
type FnGetInterfaceDescriptor =
    unsafe extern "system" fn(FtHandle, u8, *mut FtInterfaceDescriptor) -> u32;
type FnGetPipeInformation =
    unsafe extern "system" fn(FtHandle, u8, u8, *mut FtPipeInformation) -> u32;
type FnGetStringDescriptor = unsafe extern "system" fn(FtHandle, u8, *mut c_void) -> u32;
type FnGetDescriptor = unsafe extern "system" fn(FtHandle, u8, u8, *mut u8, u32, *mut u32) -> u32;
type FnControlTransfer =
    unsafe extern "system" fn(FtHandle, FtSetupPacket, *mut u8, u32, *mut u32) -> u32;
type FnSetNotificationCallback =
    unsafe extern "system" fn(FtHandle, *const c_void, *mut c_void) -> u32;
type FnClearNotificationCallback = unsafe extern "system" fn(FtHandle);
type FnGetChipConfiguration = unsafe extern "system" fn(FtHandle, *mut Ft60xConfiguration) -> u32;
type FnSetChipConfiguration = unsafe extern "system" fn(FtHandle, *const Ft60xConfiguration) -> u32;
type FnGetFirmwareVersion = unsafe extern "system" fn(FtHandle, *mut u32) -> u32;
type FnResetDevicePort = unsafe extern "system" fn(FtHandle) -> u32;
type FnCycleDevicePort = unsafe extern "system" fn(FtHandle) -> u32;
type FnCreateDeviceInfoList = unsafe extern "system" fn(*mut u32) -> u32;
type FnGetDeviceInfoList = unsafe extern "system" fn(*mut FtDeviceListInfoNode, *mut u32) -> u32;
type FnGetDeviceInfoDetail = unsafe extern "system" fn(
    u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut c_void,
    *mut c_void,
    *mut FtHandle,
) -> u32;
type FnListDevices = unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> u32;
type FnIsDevicePath = unsafe extern "system" fn(FtHandle, *const c_char) -> u32;
type FnGetDriverVersion = unsafe extern "system" fn(FtHandle, *mut u32) -> u32;
type FnGetLibraryVersion = unsafe extern "system" fn(*mut u32) -> u32;
type FnSetPipeTimeout = unsafe extern "system" fn(FtHandle, u8, u32) -> u32;
type FnEnableGpio = unsafe extern "system" fn(FtHandle, u32, u32) -> u32;
type FnWriteGpio = unsafe extern "system" fn(FtHandle, u32, u32) -> u32;
type FnReadGpio = unsafe extern "system" fn(FtHandle, *mut u32) -> u32;
type FnSetGpioPull = unsafe extern "system" fn(FtHandle, u32, u32) -> u32;

// Linux/macOS optional functions
type FnWritePipeAsync =
    unsafe extern "system" fn(FtHandle, u8, *const u8, u32, *mut u32, *mut c_void) -> u32;
type FnReadPipeAsync =
    unsafe extern "system" fn(FtHandle, u8, *mut u8, u32, *mut u32, *mut c_void) -> u32;
type FnSetGpio = unsafe extern "system" fn(FtHandle, u8, u8) -> u32;
type FnGetGpio = unsafe extern "system" fn(FtHandle, u8, *const c_void, *mut c_void, u16) -> u32;
type FnSetTransferParams = unsafe extern "system" fn(*const FtTransferConf, u32) -> u32;
type FnGetTransferParams = unsafe extern "system" fn(*mut FtTransferConf, u32) -> u32;
type FnGetQueueStatusPipe = unsafe extern "system" fn(FtHandle, u8, *mut u32) -> u32;
type FnGetUnsentBuffer = unsafe extern "system" fn(FtHandle, u8, *mut u8, *mut u32) -> u32;

// Windows optional functions
type FnGetSuspendTimeout = unsafe extern "system" fn(FtHandle, *mut u32) -> u32;
type FnSetSuspendTimeout = unsafe extern "system" fn(FtHandle, u32) -> u32;
type FnGetPipeTimeout = unsafe extern "system" fn(FtHandle, u8, *mut u32) -> u32;

#[allow(dead_code)]
struct D3xxApi {
    _lib: Library,
    create: FnCreate,
    close: FnClose,
    get_vid_pid: FnGetVidPid,
    write_pipe: FnPipeWrite,
    read_pipe: FnPipeIo,
    write_pipe_ex: FnPipeWrite,
    read_pipe_ex: FnPipeIo,
    get_overlapped_result: FnGetOverlappedResult,
    initialize_overlapped: FnInitializeOverlapped,
    release_overlapped: FnReleaseOverlapped,
    set_stream_pipe: FnSetStreamPipe,
    clear_stream_pipe: FnClearStreamPipe,
    flush_pipe: FnFlushPipe,
    abort_pipe: FnAbortPipe,
    get_device_descriptor: FnGetDeviceDescriptor,
    get_configuration_descriptor: FnGetConfigurationDescriptor,
    get_interface_descriptor: FnGetInterfaceDescriptor,
    get_pipe_information: FnGetPipeInformation,
    get_string_descriptor: FnGetStringDescriptor,
    get_descriptor: FnGetDescriptor,
    control_transfer: FnControlTransfer,
    set_notification_callback: FnSetNotificationCallback,
    clear_notification_callback: FnClearNotificationCallback,
    get_chip_configuration: FnGetChipConfiguration,
    set_chip_configuration: FnSetChipConfiguration,
    get_firmware_version: FnGetFirmwareVersion,
    reset_device_port: FnResetDevicePort,
    cycle_device_port: FnCycleDevicePort,
    create_device_info_list: FnCreateDeviceInfoList,
    get_device_info_list: FnGetDeviceInfoList,
    get_device_info_detail: FnGetDeviceInfoDetail,
    list_devices: FnListDevices,
    is_device_path: FnIsDevicePath,
    get_driver_version: FnGetDriverVersion,
    get_library_version: FnGetLibraryVersion,
    set_pipe_timeout: FnSetPipeTimeout,
    enable_gpio: FnEnableGpio,
    write_gpio: FnWriteGpio,
    read_gpio: FnReadGpio,
    set_gpio_pull: FnSetGpioPull,
    // Optional platform-specific
    write_pipe_async: Option<FnWritePipeAsync>,
    read_pipe_async: Option<FnReadPipeAsync>,
    set_gpio: Option<FnSetGpio>,
    get_gpio: Option<FnGetGpio>,
    set_transfer_params: Option<FnSetTransferParams>,
    get_transfer_params: Option<FnGetTransferParams>,
    get_read_queue_status: Option<FnGetQueueStatusPipe>,
    get_write_queue_status: Option<FnGetQueueStatusPipe>,
    get_unsent_buffer: Option<FnGetUnsentBuffer>,
    get_suspend_timeout: Option<FnGetSuspendTimeout>,
    set_suspend_timeout: Option<FnSetSuspendTimeout>,
    get_pipe_timeout: Option<FnGetPipeTimeout>,
}

unsafe impl Send for D3xxApi {}
unsafe impl Sync for D3xxApi {}

unsafe fn get_sym<T: Copy>(lib: &Library, name: &[u8]) -> Result<T> {
    let sym = unsafe { lib.get::<T>(name) }.map_err(|e| {
        InterfaceError::LibraryLoad(format!(
            "symbol {} not found in D3XX library: {e}",
            String::from_utf8_lossy(name).trim_end_matches('\0')
        ))
    })?;
    Ok(*sym)
}

unsafe fn get_opt_sym<T: Copy>(lib: &Library, name: &[u8]) -> Option<T> {
    unsafe { lib.get::<T>(name) }.ok().map(|s| *s)
}

impl D3xxApi {
    fn load() -> Result<Self> {
        let lib = load_d3xx_library()?;
        unsafe {
            Ok(Self {
                create: get_sym(&lib, b"FT_Create\0")?,
                close: get_sym(&lib, b"FT_Close\0")?,
                get_vid_pid: get_sym(&lib, b"FT_GetVIDPID\0")?,
                write_pipe: get_sym(&lib, b"FT_WritePipe\0")?,
                read_pipe: get_sym(&lib, b"FT_ReadPipe\0")?,
                write_pipe_ex: get_sym(&lib, b"FT_WritePipeEx\0")?,
                read_pipe_ex: get_sym(&lib, b"FT_ReadPipeEx\0")?,
                get_overlapped_result: get_sym(&lib, b"FT_GetOverlappedResult\0")?,
                initialize_overlapped: get_sym(&lib, b"FT_InitializeOverlapped\0")?,
                release_overlapped: get_sym(&lib, b"FT_ReleaseOverlapped\0")?,
                set_stream_pipe: get_sym(&lib, b"FT_SetStreamPipe\0")?,
                clear_stream_pipe: get_sym(&lib, b"FT_ClearStreamPipe\0")?,
                flush_pipe: get_sym(&lib, b"FT_FlushPipe\0")?,
                abort_pipe: get_sym(&lib, b"FT_AbortPipe\0")?,
                get_device_descriptor: get_sym(&lib, b"FT_GetDeviceDescriptor\0")?,
                get_configuration_descriptor: get_sym(&lib, b"FT_GetConfigurationDescriptor\0")?,
                get_interface_descriptor: get_sym(&lib, b"FT_GetInterfaceDescriptor\0")?,
                get_pipe_information: get_sym(&lib, b"FT_GetPipeInformation\0")?,
                get_string_descriptor: get_sym(&lib, b"FT_GetStringDescriptor\0")?,
                get_descriptor: get_sym(&lib, b"FT_GetDescriptor\0")?,
                control_transfer: get_sym(&lib, b"FT_ControlTransfer\0")?,
                set_notification_callback: get_sym(&lib, b"FT_SetNotificationCallback\0")?,
                clear_notification_callback: get_sym(&lib, b"FT_ClearNotificationCallback\0")?,
                get_chip_configuration: get_sym(&lib, b"FT_GetChipConfiguration\0")?,
                set_chip_configuration: get_sym(&lib, b"FT_SetChipConfiguration\0")?,
                get_firmware_version: get_sym(&lib, b"FT_GetFirmwareVersion\0")?,
                reset_device_port: get_sym(&lib, b"FT_ResetDevicePort\0")?,
                cycle_device_port: get_sym(&lib, b"FT_CycleDevicePort\0")?,
                create_device_info_list: get_sym(&lib, b"FT_CreateDeviceInfoList\0")?,
                get_device_info_list: get_sym(&lib, b"FT_GetDeviceInfoList\0")?,
                get_device_info_detail: get_sym(&lib, b"FT_GetDeviceInfoDetail\0")?,
                list_devices: get_sym(&lib, b"FT_ListDevices\0")?,
                is_device_path: get_sym(&lib, b"FT_IsDevicePath\0")?,
                get_driver_version: get_sym(&lib, b"FT_GetDriverVersion\0")?,
                get_library_version: get_sym(&lib, b"FT_GetLibraryVersion\0")?,
                set_pipe_timeout: get_sym(&lib, b"FT_SetPipeTimeout\0")?,
                enable_gpio: get_sym(&lib, b"FT_EnableGPIO\0")?,
                write_gpio: get_sym(&lib, b"FT_WriteGPIO\0")?,
                read_gpio: get_sym(&lib, b"FT_ReadGPIO\0")?,
                set_gpio_pull: get_sym(&lib, b"FT_SetGPIOPull\0")?,
                write_pipe_async: get_opt_sym(&lib, b"FT_WritePipeAsync\0"),
                read_pipe_async: get_opt_sym(&lib, b"FT_ReadPipeAsync\0"),
                set_gpio: get_opt_sym(&lib, b"FT_SetGPIO\0"),
                get_gpio: get_opt_sym(&lib, b"FT_GetGPIO\0"),
                set_transfer_params: get_opt_sym(&lib, b"FT_SetTransferParams\0"),
                get_transfer_params: get_opt_sym(&lib, b"FT_GetTransferParams\0"),
                get_read_queue_status: get_opt_sym(&lib, b"FT_GetReadQueueStatus\0"),
                get_write_queue_status: get_opt_sym(&lib, b"FT_GetWriteQueueStatus\0"),
                get_unsent_buffer: get_opt_sym(&lib, b"FT_GetUnsentBuffer\0"),
                get_suspend_timeout: get_opt_sym(&lib, b"FT_GetSuspendTimeout\0"),
                set_suspend_timeout: get_opt_sym(&lib, b"FT_SetSuspendTimeout\0"),
                get_pipe_timeout: get_opt_sym(&lib, b"FT_GetPipeTimeout\0"),
                _lib: lib,
            })
        }
    }
}

fn api() -> Result<&'static D3xxApi> {
    static API: OnceLock<std::result::Result<D3xxApi, String>> = OnceLock::new();
    let res = API.get_or_init(|| D3xxApi::load().map_err(|e| e.to_string()));
    res.as_ref()
        .map_err(|msg| InterfaceError::LibraryLoad(msg.clone()))
}

fn check_status(status: u32, function: &str) -> Result<()> {
    if status == FT_OK {
        Ok(())
    } else {
        Err(InterfaceError::D3xx {
            function: function.to_owned(),
            code: status,
        })
    }
}

fn c_bytes_to_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

struct SharedD3xxHandle {
    handle: FtHandle,
    closed: AtomicBool,
}

unsafe impl Send for SharedD3xxHandle {}
unsafe impl Sync for SharedD3xxHandle {}

impl SharedD3xxHandle {
    fn close_now(&self) -> Result<()> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let api = api()?;
        let status = unsafe { (api.close)(self.handle) };
        check_status(status, "FT_Close")
    }
}

impl Drop for SharedD3xxHandle {
    fn drop(&mut self) {
        if !self.closed.swap(true, Ordering::AcqRel)
            && let Ok(api) = api()
        {
            unsafe {
                (api.close)(self.handle);
            }
        }
    }
}

pub struct OverlappedContext {
    shared: Arc<SharedD3xxHandle>,
    overlapped: Box<[u64; 8]>, // 64 bytes, 8-byte aligned, stable heap address across moves
    buffer: Vec<u8>,
    pending_pipe: Option<u8>,
}

unsafe impl Send for OverlappedContext {}

impl OverlappedContext {
    pub fn get_result(&mut self, wait: bool) -> Result<(usize, D3xxStatus)> {
        let api = api()?;
        let mut bytes_transferred: u32 = 0;
        let status = unsafe {
            (api.get_overlapped_result)(
                self.shared.handle,
                self.overlapped.as_mut_ptr().cast::<c_void>(),
                &mut bytes_transferred,
                i32::from(wait),
            )
        };
        let ft_status = D3xxStatus::from_code(status).ok_or_else(|| {
            InterfaceError::InvalidArgument(format!("Unknown FT_STATUS code: {status}"))
        })?;
        if wait || ft_status != D3xxStatus::IoIncomplete {
            self.pending_pipe = None;
        }
        Ok((bytes_transferred as usize, ft_status))
    }

    pub fn get_result_bytes(&mut self, wait: bool) -> Result<(Vec<u8>, D3xxStatus)> {
        let (transferred, status) = self.get_result(wait)?;
        let len = transferred.min(self.buffer.len());
        Ok((self.buffer[..len].to_vec(), status))
    }
}

impl Drop for OverlappedContext {
    fn drop(&mut self) {
        if let Ok(api) = api() {
            if let Some(pipe_id) = self.pending_pipe.take() {
                let mut bytes_transferred: u32 = 0;
                unsafe {
                    (api.abort_pipe)(self.shared.handle, pipe_id);
                    (api.get_overlapped_result)(
                        self.shared.handle,
                        self.overlapped.as_mut_ptr().cast::<c_void>(),
                        &mut bytes_transferred,
                        1,
                    );
                }
            }
            unsafe {
                (api.release_overlapped)(
                    self.shared.handle,
                    self.overlapped.as_mut_ptr().cast::<c_void>(),
                );
            }
        }
    }
}

pub struct D3xxConnection {
    handle: FtHandle,
    shared: Arc<SharedD3xxHandle>,
}

unsafe impl Send for D3xxConnection {}

impl D3xxConnection {
    pub fn handle(&self) -> FtHandle {
        self.handle
    }

    pub fn close(self) -> Result<()> {
        match Arc::try_unwrap(self.shared) {
            Ok(shared) => shared.close_now(),
            // OverlappedContext still references the handle; SharedD3xxHandle::drop will close it
            // once all in-flight overlapped operations finish and drop.
            Err(_shared) => Ok(()),
        }
    }

    pub fn get_device_info(&self) -> Result<D3xxDeviceInfo> {
        let api = api()?;
        let mut num_devs: u32 = 0;
        let status = unsafe { (api.create_device_info_list)(&mut num_devs) };
        check_status(status, "FT_CreateDeviceInfoList")?;
        if num_devs == 0 {
            return Err(InterfaceError::DeviceNotFound(
                "No D3XX devices found".into(),
            ));
        }

        let mut nodes = vec![FtDeviceListInfoNode::default(); num_devs as usize];
        let status = unsafe { (api.get_device_info_list)(nodes.as_mut_ptr(), &mut num_devs) };
        check_status(status, "FT_GetDeviceInfoList")?;

        let count = (num_devs as usize).min(nodes.len());
        for node in &nodes[..count] {
            if node.ft_handle == self.handle {
                return Ok(D3xxDeviceInfo {
                    flags: node.flags,
                    dev_type: node.dev_type,
                    id: node.id,
                    loc_id: node.loc_id,
                    serial_number: c_bytes_to_string(&node.serial_number),
                    description: c_bytes_to_string(&node.description),
                });
            }
        }

        Err(InterfaceError::DeviceNotFound(format!(
            "Device with handle {:?} not found in device info list",
            self.handle
        )))
    }

    pub fn is_connected(&self) -> bool {
        let Ok(api) = api() else {
            return false;
        };
        let mut num_devs: u32 = 0;
        if unsafe { (api.create_device_info_list)(&mut num_devs) } != FT_OK || num_devs == 0 {
            return false;
        }
        let mut nodes = vec![FtDeviceListInfoNode::default(); num_devs as usize];
        if unsafe { (api.get_device_info_list)(nodes.as_mut_ptr(), &mut num_devs) } != FT_OK {
            return false;
        }
        let count = (num_devs as usize).min(nodes.len());
        nodes[..count].iter().any(|n| n.ft_handle == self.handle)
    }

    pub fn set_defaults(&self) -> Result<()> {
        self.set_pipe_timeout(0x02, 5000)?;
        self.set_pipe_timeout(0x82, 5000)?;
        self.clear_stream_pipe(true, true, 0)?;
        self.flush_pipe(0x02)?;
        self.flush_pipe(0x82)?;
        Ok(())
    }

    pub fn set_pipe_timeout(&self, pipe_id: u8, timeout_ms: u32) -> Result<()> {
        let api = api()?;
        let status = unsafe { (api.set_pipe_timeout)(self.handle, pipe_id, timeout_ms) };
        check_status(status, "FT_SetPipeTimeout")
    }

    pub fn flush_pipe(&self, pipe_id: u8) -> Result<()> {
        let api = api()?;
        let status = unsafe { (api.flush_pipe)(self.handle, pipe_id) };
        check_status(status, "FT_FlushPipe")
    }

    pub fn abort_pipe(&self, pipe_id: u8) -> Result<()> {
        let api = api()?;
        let status = unsafe { (api.abort_pipe)(self.handle, pipe_id) };
        check_status(status, "FT_AbortPipe")
    }

    pub fn set_stream_pipe(
        &self,
        all_write_pipes: bool,
        all_read_pipes: bool,
        pipe_id: u8,
        stream_size: u32,
    ) -> Result<()> {
        let api = api()?;
        let status = unsafe {
            (api.set_stream_pipe)(
                self.handle,
                i32::from(all_write_pipes),
                i32::from(all_read_pipes),
                pipe_id,
                stream_size,
            )
        };
        check_status(status, "FT_SetStreamPipe")
    }

    pub fn clear_stream_pipe(
        &self,
        all_write_pipes: bool,
        all_read_pipes: bool,
        pipe_id: u8,
    ) -> Result<()> {
        let api = api()?;
        let status = unsafe {
            (api.clear_stream_pipe)(
                self.handle,
                i32::from(all_write_pipes),
                i32::from(all_read_pipes),
                pipe_id,
            )
        };
        check_status(status, "FT_ClearStreamPipe")
    }

    pub fn read_pipe(&self, fifo_id: u8, buffer: &mut [u8], timeout_ms: u32) -> Result<usize> {
        let api = api()?;
        let mut bytes_transferred: u32 = 0;
        let len = u32::try_from(buffer.len())
            .map_err(|_| InterfaceError::InvalidArgument("buffer exceeds u32::MAX".into()))?;

        #[cfg(target_os = "windows")]
        let status = unsafe {
            (api.read_pipe_ex)(
                self.handle,
                fifo_id,
                buffer.as_mut_ptr(),
                len,
                &mut bytes_transferred,
                ptr::null_mut(),
            )
        };

        #[cfg(not(target_os = "windows"))]
        let status = unsafe {
            (api.read_pipe_ex)(
                self.handle,
                fifo_id,
                buffer.as_mut_ptr(),
                len,
                &mut bytes_transferred,
                timeout_ms,
            )
        };
        #[cfg(target_os = "windows")]
        let _ = timeout_ms;

        if status != FT_OK && status != FT_TIMEOUT {
            return Err(InterfaceError::D3xx {
                function: "FT_ReadPipeEx".into(),
                code: status,
            });
        }
        Ok(bytes_transferred as usize)
    }

    pub fn write_pipe(&self, fifo_id: u8, data: &[u8], timeout_ms: u32) -> Result<usize> {
        let api = api()?;
        let mut bytes_transferred: u32 = 0;
        let len = u32::try_from(data.len())
            .map_err(|_| InterfaceError::InvalidArgument("buffer exceeds u32::MAX".into()))?;

        #[cfg(target_os = "windows")]
        let status = unsafe {
            (api.write_pipe_ex)(
                self.handle,
                fifo_id,
                data.as_ptr(),
                len,
                &mut bytes_transferred,
                ptr::null_mut(),
            )
        };

        #[cfg(not(target_os = "windows"))]
        let status = unsafe {
            (api.write_pipe_ex)(
                self.handle,
                fifo_id,
                data.as_ptr(),
                len,
                &mut bytes_transferred,
                timeout_ms,
            )
        };
        #[cfg(target_os = "windows")]
        let _ = timeout_ms;

        check_status(status, "FT_WritePipeEx")?;
        Ok(bytes_transferred as usize)
    }

    pub fn read_bytes(&self, fifo_id: u8, count: usize, timeout_ms: u32) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; count];
        let n = self.read_pipe(fifo_id, &mut buf, timeout_ms)?;
        buf.truncate(n);
        Ok(buf)
    }

    pub fn write_bytes(&self, fifo_id: u8, data: &[u8], timeout_ms: u32) -> Result<usize> {
        self.write_pipe(fifo_id, data, timeout_ms)
    }

    pub fn initialize_overlapped(&self) -> Result<OverlappedContext> {
        let api = api()?;
        let mut overlapped = Box::new([0u64; 8]);
        let status = unsafe {
            (api.initialize_overlapped)(self.handle, overlapped.as_mut_ptr().cast::<c_void>())
        };
        check_status(status, "FT_InitializeOverlapped")?;
        Ok(OverlappedContext {
            shared: Arc::clone(&self.shared),
            overlapped,
            buffer: Vec::new(),
            pending_pipe: None,
        })
    }

    pub fn read_pipe_async(&self, fifo_id: u8, count: usize) -> Result<(usize, OverlappedContext)> {
        let mut ctx = self.initialize_overlapped()?;
        ctx.buffer = vec![0u8; count];
        let transferred = self.read_pipe_async_into(fifo_id, &mut ctx)?;
        Ok((transferred, ctx))
    }

    pub fn read_pipe_async_into(&self, fifo_id: u8, ctx: &mut OverlappedContext) -> Result<usize> {
        let api = api()?;
        let mut bytes_transferred: u32 = 0;
        let len = u32::try_from(ctx.buffer.len())
            .map_err(|_| InterfaceError::InvalidArgument("buffer exceeds u32::MAX".into()))?;

        #[cfg(target_os = "windows")]
        let status = unsafe {
            (api.read_pipe_ex)(
                self.handle,
                fifo_id,
                ctx.buffer.as_mut_ptr(),
                len,
                &mut bytes_transferred,
                ctx.overlapped.as_mut_ptr().cast::<c_void>(),
            )
        };

        #[cfg(not(target_os = "windows"))]
        let status = {
            let read_async = api.read_pipe_async.ok_or_else(|| {
                InterfaceError::Unsupported(
                    "FT_ReadPipeAsync not available on this platform".into(),
                )
            })?;
            unsafe {
                read_async(
                    self.handle,
                    fifo_id,
                    ctx.buffer.as_mut_ptr(),
                    len,
                    &mut bytes_transferred,
                    ctx.overlapped.as_mut_ptr().cast::<c_void>(),
                )
            }
        };

        if status == FT_IO_PENDING {
            ctx.pending_pipe = Some(0x82u8.wrapping_add(fifo_id));
        } else if status == FT_OK {
            ctx.pending_pipe = None;
        } else {
            ctx.pending_pipe = None;
            return Err(InterfaceError::D3xx {
                function: "readPipeAsync".into(),
                code: status,
            });
        }
        Ok(bytes_transferred as usize)
    }

    pub fn write_pipe_async(&self, fifo_id: u8, data: &[u8]) -> Result<(usize, OverlappedContext)> {
        let mut ctx = self.initialize_overlapped()?;
        ctx.buffer = data.to_vec();
        let transferred = self.write_pipe_async_from(fifo_id, &mut ctx)?;
        Ok((transferred, ctx))
    }

    pub fn write_pipe_async_from(&self, fifo_id: u8, ctx: &mut OverlappedContext) -> Result<usize> {
        let api = api()?;
        let mut bytes_transferred: u32 = 0;
        let len = u32::try_from(ctx.buffer.len())
            .map_err(|_| InterfaceError::InvalidArgument("buffer exceeds u32::MAX".into()))?;

        #[cfg(target_os = "windows")]
        let status = unsafe {
            (api.write_pipe_ex)(
                self.handle,
                fifo_id,
                ctx.buffer.as_ptr(),
                len,
                &mut bytes_transferred,
                ctx.overlapped.as_mut_ptr().cast::<c_void>(),
            )
        };

        #[cfg(not(target_os = "windows"))]
        let status = {
            let write_async = api.write_pipe_async.ok_or_else(|| {
                InterfaceError::Unsupported(
                    "FT_WritePipeAsync not available on this platform".into(),
                )
            })?;
            unsafe {
                write_async(
                    self.handle,
                    fifo_id,
                    ctx.buffer.as_ptr(),
                    len,
                    &mut bytes_transferred,
                    ctx.overlapped.as_mut_ptr().cast::<c_void>(),
                )
            }
        };

        if status == FT_IO_PENDING {
            ctx.pending_pipe = Some(0x02u8.wrapping_add(fifo_id));
        } else if status == FT_OK {
            ctx.pending_pipe = None;
        } else {
            ctx.pending_pipe = None;
            return Err(InterfaceError::D3xx {
                function: "writePipeAsync".into(),
                code: status,
            });
        }
        Ok(bytes_transferred as usize)
    }

    pub fn get_vid_pid(&self) -> Result<(u16, u16)> {
        let api = api()?;
        let (mut vid, mut pid) = (0u16, 0u16);
        let status = unsafe { (api.get_vid_pid)(self.handle, &mut vid, &mut pid) };
        check_status(status, "FT_GetVIDPID")?;
        Ok((vid, pid))
    }

    pub fn get_firmware_version(&self) -> Result<u32> {
        let api = api()?;
        let mut ver = 0u32;
        let status = unsafe { (api.get_firmware_version)(self.handle, &mut ver) };
        check_status(status, "FT_GetFirmwareVersion")?;
        Ok(ver)
    }

    pub fn is_device_path(&self, path: &str) -> Result<bool> {
        let api = api()?;
        let cstr = std::ffi::CString::new(path)
            .map_err(|_| InterfaceError::InvalidArgument("path contains NUL byte".into()))?;
        let status = unsafe { (api.is_device_path)(self.handle, cstr.as_ptr()) };
        Ok(status == FT_OK)
    }
}

pub struct D3xx;

impl D3xx {
    pub fn find_devices() -> Result<Vec<D3xxDeviceInfo>> {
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
            .map(|node| D3xxDeviceInfo {
                flags: node.flags,
                dev_type: node.dev_type,
                id: node.id,
                loc_id: node.loc_id,
                serial_number: c_bytes_to_string(&node.serial_number),
                description: c_bytes_to_string(&node.description),
            })
            .collect())
    }

    pub fn check_channel_config(device_index: usize) -> Result<()> {
        let api = api()?;
        let mut handle: FtHandle = ptr::null_mut();
        let status =
            unsafe { (api.create)(device_index as *mut c_void, FT_OPEN_BY_INDEX, &mut handle) };
        check_status(status, "FT_Create (by index)")?;

        struct HandleGuard<'a>(&'a D3xxApi, FtHandle, bool);
        impl Drop for HandleGuard<'_> {
            fn drop(&mut self) {
                if !self.2 {
                    unsafe {
                        (self.0.close)(self.1);
                    }
                }
            }
        }

        let mut guard = HandleGuard(api, handle, false);
        let mut conf = Ft60xConfiguration::default();
        let status = unsafe { (api.get_chip_configuration)(guard.1, &mut conf) };
        check_status(status, "FT_GetChipConfiguration")?;

        let new_fifo_clock = CONFIGURATION_FIFO_CLK_100;
        let new_fifo_mode = CONFIGURATION_FIFO_MODE_245;
        let new_channel_config = CONFIGURATION_CHANNEL_CONFIG_1;
        let mut new_opt_feature = conf.optional_feature_support;
        new_opt_feature |= CONFIGURATION_OPTIONAL_FEATURE_DISABLEUNDERRUN_INCHALL;
        new_opt_feature |= CONFIGURATION_OPTIONAL_FEATURE_DISABLECANCELSESSIONUNDERRUN;
        new_opt_feature &= !CONFIGURATION_OPTIONAL_FEATURE_ENABLENOTIFICATIONMESSAGE_INCHALL;

        if conf.fifo_clock != new_fifo_clock
            || conf.fifo_mode != new_fifo_mode
            || conf.channel_config != new_channel_config
            || conf.optional_feature_support != new_opt_feature
        {
            conf.fifo_clock = new_fifo_clock;
            conf.fifo_mode = new_fifo_mode;
            conf.channel_config = new_channel_config;
            conf.optional_feature_support = new_opt_feature;

            let status = unsafe { (api.set_chip_configuration)(guard.1, &conf) };
            check_status(status, "FT_SetChipConfiguration")?;
            Log::println("New chip configuration!");

            unsafe {
                (api.close)(guard.1);
            }
            guard.2 = true;

            std::thread::sleep(Duration::from_millis(1000));

            let mut re_enum: u32 = 0;
            unsafe {
                (api.create_device_info_list)(&mut re_enum);
            }
        }

        Ok(())
    }

    pub fn connect_device(device_index: usize) -> Result<D3xxConnection> {
        Self::check_channel_config(device_index)?;
        let api = api()?;

        if let Some(set_transfer_params) = api.set_transfer_params {
            let mut conf = FtTransferConf {
                w_struct_size: std::mem::size_of::<FtTransferConf>() as u16,
                ..Default::default()
            };
            conf.pipe[FT_PIPE_DIR_IN].f_non_thread_safe_transfer = 1;
            conf.pipe[FT_PIPE_DIR_OUT].f_non_thread_safe_transfer = 1;

            for i in 0..4u32 {
                let status = unsafe { set_transfer_params(&conf, i) };
                check_status(status, &format!("FT_SetTransferParams (pipe {i})"))?;
            }
        }

        let mut handle: FtHandle = ptr::null_mut();
        let status =
            unsafe { (api.create)(device_index as *mut c_void, FT_OPEN_BY_INDEX, &mut handle) };
        check_status(status, "FT_Create (by index)")?;

        let connection = D3xxConnection {
            handle,
            shared: Arc::new(SharedD3xxHandle {
                handle,
                closed: AtomicBool::new(false),
            }),
        };
        connection.set_defaults()?;
        Ok(connection)
    }

    pub fn get_library_version() -> Result<u32> {
        let api = api()?;
        let mut ver = 0u32;
        let status = unsafe { (api.get_library_version)(&mut ver) };
        check_status(status, "FT_GetLibraryVersion")?;
        Ok(ver)
    }
}

pub fn decode_c_str(bytes: &[u8]) -> &str {
    let Some(nul_pos) = bytes.iter().position(|&b| b == 0) else {
        return std::str::from_utf8(bytes).unwrap_or("");
    };
    CStr::from_bytes_with_nul(&bytes[..=nul_pos])
        .ok()
        .and_then(|c| c.to_str().ok())
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::decode_c_str;

    #[test]
    fn decode_c_str_handles_empty_nul_terminated_unterminated_and_invalid_utf8() {
        assert_eq!(decode_c_str(&[]), "");
        assert_eq!(decode_c_str(b"\0"), "");
        assert_eq!(decode_c_str(b"Alchitry Ft\0trailing"), "Alchitry Ft");
        assert_eq!(decode_c_str(b"unterminated"), "unterminated");
        assert_eq!(decode_c_str(b"\xFF\xFE\0"), "");
        assert_eq!(decode_c_str(b"\xFF\xFE"), "");
    }
}
