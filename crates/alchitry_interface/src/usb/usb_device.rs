use std::sync::OnceLock;
use std::time::{Duration, Instant};

use alchitry_boards::Board;
use rusb::{Context, Device, DeviceHandle, UsbContext};

use crate::board::{ALL_BOARDS, BoardHardwareExt};
use crate::error::{InterfaceError, Result};
use crate::usb::ftdi::enums::DetachMode;

const FT2232_H_VID: u16 = 0x0403;
const FT2232_H_PID: u16 = 0x6010;
const CHUNK_SIZE: usize = 16384;

pub struct UsbDeviceEntry {
    pub board: Option<Board>,
    pub device: Device<Context>,
}

fn shared_context() -> Option<&'static Context> {
    static CTX: OnceLock<Option<Context>> = OnceLock::new();
    CTX.get_or_init(|| {
        let _guard = crate::usb::ftdi::native_loader::native_usb_init_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Context::new().ok()
    })
    .as_ref()
}

pub fn has_libusb() -> bool {
    shared_context().is_some()
}

pub struct UsbDevice {
    pub(crate) handle: DeviceHandle<Context>,
    pub(crate) interface_number: u8,
    pub(crate) in_endpoint: u8,
    pub(crate) out_endpoint: u8,
    pub(crate) read_buffer: Vec<u8>,
    pub(crate) read_pos: usize,
    pub(crate) read_len: usize,
    pub(crate) max_packet_size: usize,
    pub read_timeout_ms: u32,
    pub write_timeout_ms: u32,
}

impl UsbDevice {
    pub fn open(
        dev: &Device<Context>,
        interface_number: u8,
        in_endpoint: u8,
        out_endpoint: u8,
        detach_mode: DetachMode,
    ) -> Result<Self> {
        let desc = dev.device_descriptor()?;
        let config = dev.config_descriptor(0)?;
        let cfg0 = config.number();

        let handle = dev.open()?;

        match detach_mode {
            DetachMode::AutoDetachSioModule => {
                let _ = handle.detach_kernel_driver(interface_number);
            }
            DetachMode::AutoDetachReattachSioModule => {
                if let Err(rusb::Error::NotSupported) = handle.set_auto_detach_kernel_driver(true) {
                    let _ = handle.detach_kernel_driver(interface_number);
                }
            }
            DetachMode::DontDetachSioModule => {}
        }

        let cfg = handle.active_configuration()?;
        if desc.num_configurations() > 0
            && cfg != cfg0
            && let Err(err) = handle.set_active_configuration(cfg0)
        {
            return Err(match err {
                rusb::Error::Access => InterfaceError::LibUsb {
                    message: "inappropriate permissions on device!".into(),
                    code: -8,
                },
                _ => InterfaceError::LibUsb {
                    message: "unable to set usb configuration. Make sure the default Ftdi driver is not in use".into(),
                    code: -3,
                },
            });
        }

        if let Err(err) = handle.claim_interface(interface_number) {
            return Err(match err {
                rusb::Error::Access => InterfaceError::LibUsb {
                    message: "inappropriate permissions on device!".into(),
                    code: -8,
                },
                _ => InterfaceError::LibUsb {
                    message: "unable to claim usb device. Make sure the default Ftdi driver is not in use".into(),
                    code: -5,
                },
            });
        }

        let max_packet_size = determine_max_packet_size(dev, interface_number, 512);
        if max_packet_size == 0 {
            return Err(InterfaceError::LibUsb {
                message: "maxPacketSize was not greater than 0".into(),
                code: -1,
            });
        }

        Ok(Self {
            handle,
            interface_number,
            in_endpoint,
            out_endpoint,
            read_buffer: vec![0u8; CHUNK_SIZE],
            read_pos: 0,
            read_len: 0,
            max_packet_size,
            read_timeout_ms: 5000,
            write_timeout_ms: 5000,
        })
    }

    pub fn read_remaining(&self) -> usize {
        self.read_len.saturating_sub(self.read_pos)
    }

    pub fn reset_read_buffer(&mut self) {
        self.read_pos = 0;
        self.read_len = 0;
    }

    pub fn write_data(&mut self, data: &[u8]) -> Result<usize> {
        let mut offset = 0;
        let timeout = Duration::from_millis(u64::from(self.write_timeout_ms));
        while offset < data.len() {
            let written = self
                .handle
                .write_bulk(self.in_endpoint, &data[offset..], timeout)?;
            offset += written;
        }
        Ok(offset)
    }

    pub fn read_data_with_timeout(&mut self, data: &mut [u8]) -> Result<usize> {
        let mut offset = 0;
        let start = Instant::now();
        let timeout = Duration::from_millis(u64::from(self.read_timeout_ms));
        while offset < data.len() {
            let ct = self.read_data(&mut data[offset..])?;
            offset += ct;
            if offset < data.len() && start.elapsed() > timeout {
                return Ok(offset);
            }
        }
        Ok(data.len())
    }

    pub fn read_data(&mut self, data: &mut [u8]) -> Result<usize> {
        let rem = self.read_remaining();
        if data.len() <= rem {
            data.copy_from_slice(&self.read_buffer[self.read_pos..self.read_pos + data.len()]);
            self.read_pos += data.len();
            return Ok(data.len());
        }

        let mut offset = 0;
        if rem != 0 {
            data[..rem].copy_from_slice(&self.read_buffer[self.read_pos..self.read_len]);
            offset += rem;
            self.reset_read_buffer();
        }

        let timeout = Duration::from_millis(u64::from(self.read_timeout_ms));
        while offset < data.len() {
            let actual_length =
                self.handle
                    .read_bulk(self.out_endpoint, &mut self.read_buffer, timeout)?;
            if actual_length == 0 {
                self.reset_read_buffer();
                return Ok(offset);
            }
            self.read_pos = 0;
            self.read_len = actual_length;

            let needed = data.len() - offset;
            let copy_len = actual_length.min(needed);
            data[offset..offset + copy_len].copy_from_slice(&self.read_buffer[..copy_len]);
            self.read_pos = copy_len;
            offset += copy_len;
            if offset == data.len() {
                return Ok(offset);
            }
        }
        Ok(offset)
    }

    pub fn flush_read_buffer(&mut self) {
        self.reset_read_buffer();
        let mut dummy = vec![0u8; self.max_packet_size];
        let old = self.read_timeout_ms;
        self.read_timeout_ms = 100;
        let _ = self.read_data(&mut dummy);
        self.read_timeout_ms = old;
    }

    pub fn usb_find_all(
        vendor: u16,
        product: u16,
        description: Option<&str>,
        serial: Option<&str>,
    ) -> Result<Vec<Device<Context>>> {
        let ctx = shared_context().ok_or_else(|| InterfaceError::LibUsb {
            message: "libusb is not available".into(),
            code: -1,
        })?;
        let list = ctx.devices()?;
        let mut devices = Vec::new();

        for dev in list.iter() {
            let desc = dev.device_descriptor()?;
            let matches_ids = ((vendor != 0 || product != 0)
                && desc.vendor_id() == vendor
                && desc.product_id() == product)
                || (vendor == 0
                    && product == 0
                    && desc.vendor_id() == 0x0403
                    && matches!(
                        desc.product_id(),
                        0x6001 | 0x6010 | 0x6011 | 0x6014 | 0x6015
                    ));
            if !matches_ids {
                continue;
            }

            let Ok(handle) = dev.open() else {
                continue;
            };
            if let Some(expected_desc) = description {
                let Ok(s_desc) = handle.read_product_string_ascii(&desc) else {
                    continue;
                };
                if s_desc != expected_desc {
                    continue;
                }
            }
            if let Some(expected_serial) = serial {
                let Ok(s_ser) = handle.read_serial_number_string_ascii(&desc) else {
                    continue;
                };
                if s_ser != expected_serial {
                    continue;
                }
            }
            devices.push(dev);
        }

        Ok(devices)
    }

    pub fn usb_find_all_boards(serial_descriptor: bool) -> Result<Vec<UsbDeviceEntry>> {
        let ctx = shared_context().ok_or_else(|| InterfaceError::LibUsb {
            message: "libusb is not available".into(),
            code: -1,
        })?;
        let list = ctx.devices()?;
        let mut devices = Vec::new();

        for dev in list.iter() {
            let Ok(desc) = dev.device_descriptor() else {
                continue;
            };
            if desc.vendor_id() == FT2232_H_VID && desc.product_id() == FT2232_H_PID {
                let Ok(handle) = dev.open() else {
                    continue;
                };
                let Ok(s_desc) = handle.read_product_string_ascii(&desc) else {
                    continue;
                };
                let matched = ALL_BOARDS.into_iter().find(|&b| {
                    let descriptor = if serial_descriptor {
                        b.serial_usb_descriptor()
                    } else {
                        b.usb_descriptor()
                    };
                    descriptor.product.is_none_or(|product| product == s_desc)
                });
                devices.push(UsbDeviceEntry {
                    board: matched,
                    device: dev,
                });
            }
        }

        Ok(devices)
    }
}

impl Drop for UsbDevice {
    fn drop(&mut self) {
        let _ = self.handle.release_interface(self.interface_number);
    }
}

fn determine_max_packet_size(
    dev: &Device<Context>,
    interface_number: u8,
    default_size: usize,
) -> usize {
    let Ok(desc) = dev.device_descriptor() else {
        return default_size;
    };
    let Ok(config) = dev.config_descriptor(0) else {
        return default_size;
    };
    if desc.num_configurations() > 0
        && let Some(iface) = config.interfaces().nth(usize::from(interface_number))
        && let Some(iface_desc) = iface.descriptors().next()
        && let Some(endpoint) = iface_desc.endpoint_descriptors().next()
    {
        return usize::from(endpoint.max_packet_size());
    }
    default_size
}
