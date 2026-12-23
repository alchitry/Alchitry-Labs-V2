use std::fmt;

use thiserror::Error;

pub type Result<T> = std::result::Result<T, InterfaceError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum D2xxStatus {
    Ok = 0,
    InvalidHandle = 1,
    DeviceNotFound = 2,
    DeviceNotOpened = 3,
    IoError = 4,
    InsufficientResources = 5,
    InvalidParameter = 6,
    InvalidBaudRate = 7,
    DeviceNotOpenedForErase = 8,
    DeviceNotOpenedForWrite = 9,
    FailedToWriteDevice = 10,
    EepromReadFailed = 11,
    EepromWriteFailed = 12,
    EepromEraseFailed = 13,
    EepromNotPresent = 14,
    EepromNotProgrammed = 15,
    InvalidArgs = 16,
    NotSupported = 17,
    OtherError = 18,
    DeviceListNotReady = 19,
}

impl D2xxStatus {
    pub fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(Self::Ok),
            1 => Some(Self::InvalidHandle),
            2 => Some(Self::DeviceNotFound),
            3 => Some(Self::DeviceNotOpened),
            4 => Some(Self::IoError),
            5 => Some(Self::InsufficientResources),
            6 => Some(Self::InvalidParameter),
            7 => Some(Self::InvalidBaudRate),
            8 => Some(Self::DeviceNotOpenedForErase),
            9 => Some(Self::DeviceNotOpenedForWrite),
            10 => Some(Self::FailedToWriteDevice),
            11 => Some(Self::EepromReadFailed),
            12 => Some(Self::EepromWriteFailed),
            13 => Some(Self::EepromEraseFailed),
            14 => Some(Self::EepromNotPresent),
            15 => Some(Self::EepromNotProgrammed),
            16 => Some(Self::InvalidArgs),
            17 => Some(Self::NotSupported),
            18 => Some(Self::OtherError),
            19 => Some(Self::DeviceListNotReady),
            _ => None,
        }
    }

    pub fn format_code(code: u32) -> String {
        match Self::from_code(code) {
            Some(status) => status.to_string(),
            None => format!("FT_STATUS({code})"),
        }
    }
}

impl fmt::Display for D2xxStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Ok => "FT_OK",
            Self::InvalidHandle => "FT_INVALID_HANDLE",
            Self::DeviceNotFound => "FT_DEVICE_NOT_FOUND",
            Self::DeviceNotOpened => "FT_DEVICE_NOT_OPENED",
            Self::IoError => "FT_IO_ERROR",
            Self::InsufficientResources => "FT_INSUFFICIENT_RESOURCES",
            Self::InvalidParameter => "FT_INVALID_PARAMETER",
            Self::InvalidBaudRate => "FT_INVALID_BAUD_RATE",
            Self::DeviceNotOpenedForErase => "FT_DEVICE_NOT_OPENED_FOR_ERASE",
            Self::DeviceNotOpenedForWrite => "FT_DEVICE_NOT_OPENED_FOR_WRITE",
            Self::FailedToWriteDevice => "FT_FAILED_TO_WRITE_DEVICE",
            Self::EepromReadFailed => "FT_EEPROM_READ_FAILED",
            Self::EepromWriteFailed => "FT_EEPROM_WRITE_FAILED",
            Self::EepromEraseFailed => "FT_EEPROM_ERASE_FAILED",
            Self::EepromNotPresent => "FT_EEPROM_NOT_PRESENT",
            Self::EepromNotProgrammed => "FT_EEPROM_NOT_PROGRAMMED",
            Self::InvalidArgs => "FT_INVALID_ARGS",
            Self::NotSupported => "FT_NOT_SUPPORTED",
            Self::OtherError => "FT_OTHER_ERROR",
            Self::DeviceListNotReady => "FT_DEVICE_LIST_NOT_READY",
        };
        f.write_str(name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum D3xxStatus {
    Ok = 0,
    InvalidHandle = 1,
    DeviceNotFound = 2,
    DeviceNotOpened = 3,
    IoError = 4,
    InsufficientResources = 5,
    InvalidParameter = 6,
    InvalidBaudRate = 7,
    DeviceNotOpenedForErase = 8,
    DeviceNotOpenedForWrite = 9,
    FailedToWriteDevice = 10,
    MemInsufficientError = 11,
    OverflowError = 12,
    InvalidArgs = 16,
    NotSupported = 17,
    NoMoreItems = 18,
    Timeout = 19,
    OperationAborted = 20,
    ReservedPipe = 21,
    InvalidControlRequestDirection = 22,
    InvalidControlRequestType = 23,
    IoPending = 24,
    IoIncomplete = 25,
    HandleEof = 26,
    Busy = 27,
    NoSystemResources = 28,
    DeviceListNotReady = 29,
    DeviceNotConnected = 30,
    IncorrectDevicePath = 31,
    OtherError = 32,
}

impl D3xxStatus {
    pub fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(Self::Ok),
            1 => Some(Self::InvalidHandle),
            2 => Some(Self::DeviceNotFound),
            3 => Some(Self::DeviceNotOpened),
            4 => Some(Self::IoError),
            5 => Some(Self::InsufficientResources),
            6 => Some(Self::InvalidParameter),
            7 => Some(Self::InvalidBaudRate),
            8 => Some(Self::DeviceNotOpenedForErase),
            9 => Some(Self::DeviceNotOpenedForWrite),
            10 => Some(Self::FailedToWriteDevice),
            11 => Some(Self::MemInsufficientError),
            12 => Some(Self::OverflowError),
            16 => Some(Self::InvalidArgs),
            17 => Some(Self::NotSupported),
            18 => Some(Self::NoMoreItems),
            19 => Some(Self::Timeout),
            20 => Some(Self::OperationAborted),
            21 => Some(Self::ReservedPipe),
            22 => Some(Self::InvalidControlRequestDirection),
            23 => Some(Self::InvalidControlRequestType),
            24 => Some(Self::IoPending),
            25 => Some(Self::IoIncomplete),
            26 => Some(Self::HandleEof),
            27 => Some(Self::Busy),
            28 => Some(Self::NoSystemResources),
            29 => Some(Self::DeviceListNotReady),
            30 => Some(Self::DeviceNotConnected),
            31 => Some(Self::IncorrectDevicePath),
            32 => Some(Self::OtherError),
            _ => None,
        }
    }

    pub fn format_code(code: u32) -> String {
        match Self::from_code(code) {
            Some(status) => status.to_string(),
            None => format!("FT_STATUS({code})"),
        }
    }
}

impl fmt::Display for D3xxStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Ok => "FT_OK",
            Self::InvalidHandle => "FT_INVALID_HANDLE",
            Self::DeviceNotFound => "FT_DEVICE_NOT_FOUND",
            Self::DeviceNotOpened => "FT_DEVICE_NOT_OPENED",
            Self::IoError => "FT_IO_ERROR",
            Self::InsufficientResources => "FT_INSUFFICIENT_RESOURCES",
            Self::InvalidParameter => "FT_INVALID_PARAMETER",
            Self::InvalidBaudRate => "FT_INVALID_BAUD_RATE",
            Self::DeviceNotOpenedForErase => "FT_DEVICE_NOT_OPENED_FOR_ERASE",
            Self::DeviceNotOpenedForWrite => "FT_DEVICE_NOT_OPENED_FOR_WRITE",
            Self::FailedToWriteDevice => "FT_FAILED_TO_WRITE_DEVICE",
            Self::MemInsufficientError => "FT_MEM_INSUFFICIENT_ERROR",
            Self::OverflowError => "FT_OVERFLOW_ERROR",
            Self::InvalidArgs => "FT_INVALID_ARGS",
            Self::NotSupported => "FT_NOT_SUPPORTED",
            Self::NoMoreItems => "FT_NO_MORE_ITEMS",
            Self::Timeout => "FT_TIMEOUT",
            Self::OperationAborted => "FT_OPERATION_ABORTED",
            Self::ReservedPipe => "FT_RESERVED_PIPE",
            Self::InvalidControlRequestDirection => "FT_INVALID_CONTROL_REQUEST_DIRECTION",
            Self::InvalidControlRequestType => "FT_INVALID_CONTROL_REQUEST_TYPE",
            Self::IoPending => "FT_IO_PENDING",
            Self::IoIncomplete => "FT_IO_INCOMPLETE",
            Self::HandleEof => "FT_HANDLE_EOF",
            Self::Busy => "FT_BUSY",
            Self::NoSystemResources => "FT_NO_SYSTEM_RESOURCES",
            Self::DeviceListNotReady => "FT_DEVICE_LIST_NOT_READY",
            Self::DeviceNotConnected => "FT_DEVICE_NOT_CONNECTED",
            Self::IncorrectDevicePath => "FT_INCORRECT_DEVICE_PATH",
            Self::OtherError => "FT_OTHER_ERROR",
        };
        f.write_str(name)
    }
}

#[derive(Debug, Error)]
pub enum InterfaceError {
    #[error("USB error: {0}")]
    Usb(#[from] rusb::Error),

    #[error("USB error ({code}): {message}")]
    LibUsb { message: String, code: i32 },

    #[error("Serial port error: {0}")]
    Serial(#[from] serialport::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("{function} failed: {}", D2xxStatus::format_code(*code))]
    D2xx { function: String, code: u32 },

    #[error("{function} failed: {}", D3xxStatus::format_code(*code))]
    D3xx { function: String, code: u32 },

    #[error("Failed to load native library: {0}")]
    LibraryLoad(String),

    #[error("MPSSE error: {0}")]
    Mpsse(String),

    #[error("Operation timed out: {0}")]
    Timeout(String),

    #[error("Device not found: {0}")]
    DeviceNotFound(String),

    #[error("Unsupported operation: {0}")]
    Unsupported(String),

    #[error("Invalid argument: {0}")]
    InvalidArgument(String),

    #[error("Invalid bitstream: {0}")]
    InvalidBitstream(String),

    #[error("Invalid Base64 EEPROM image: {0}")]
    Base64(#[from] base64::DecodeError),
}

#[cfg(test)]
mod tests {
    use super::{D2xxStatus, D3xxStatus, InterfaceError};

    #[test]
    fn d2xx_status_from_code_format_code_and_display_cover_all_variants() {
        for code in 0..=19 {
            let status = D2xxStatus::from_code(code).expect("valid D2XX status code");
            assert_eq!(status as u32, code);
            assert!(status.to_string().starts_with("FT_"));
            assert_eq!(D2xxStatus::format_code(code), status.to_string());
        }
        assert_eq!(D2xxStatus::from_code(20), None);
        assert_eq!(D2xxStatus::format_code(99), "FT_STATUS(99)");
        assert_eq!(D2xxStatus::Ok.to_string(), "FT_OK");
        assert_eq!(
            D2xxStatus::DeviceListNotReady.to_string(),
            "FT_DEVICE_LIST_NOT_READY"
        );

        let err = InterfaceError::D2xx {
            function: "FT_Open".to_owned(),
            code: 2,
        };
        assert_eq!(err.to_string(), "FT_Open failed: FT_DEVICE_NOT_FOUND");
    }

    #[test]
    fn d3xx_status_from_code_format_code_and_display_cover_all_variants() {
        for code in (0..=12).chain(16..=32) {
            let status = D3xxStatus::from_code(code).expect("valid D3XX status code");
            assert_eq!(status as u32, code);
            assert!(status.to_string().starts_with("FT_"));
            assert_eq!(D3xxStatus::format_code(code), status.to_string());
        }
        for unknown in [13, 14, 15, 33, 999] {
            assert_eq!(D3xxStatus::from_code(unknown), None);
            assert_eq!(
                D3xxStatus::format_code(unknown),
                format!("FT_STATUS({unknown})")
            );
        }
        assert_eq!(D3xxStatus::Timeout.to_string(), "FT_TIMEOUT");
        assert_eq!(D3xxStatus::OtherError.to_string(), "FT_OTHER_ERROR");

        let err = InterfaceError::D3xx {
            function: "FT_ReadPipeEx".to_owned(),
            code: 19,
        };
        assert_eq!(err.to_string(), "FT_ReadPipeEx failed: FT_TIMEOUT");
    }
}
