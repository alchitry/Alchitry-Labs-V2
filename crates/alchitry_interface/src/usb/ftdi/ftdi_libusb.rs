use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rusb::{Context, Device, Direction, Recipient, RequestType};

use crate::error::{InterfaceError, Result};
use crate::log::Log;
use crate::usb::ftdi::Ftdi;
use crate::usb::ftdi::enums::{
    BitMode, ChipType, DetachMode, FlowControl, LineBreak, LineDatabit, LineParity, LineStopbit,
    PortInterfaceType,
};
use crate::usb::serial::SerialDevice;
use crate::usb::usb_device::UsbDevice;

// Requests
const SIO_RESET_REQUEST: u8 = 0x00;
const SIO_SET_MODEM_CTRL_REQUEST: u8 = 0x01;
const SIO_SET_FLOW_CTRL_REQUEST: u8 = 0x02;
const SIO_SET_BAUDRATE_REQUEST: u8 = 0x03;
const SIO_SET_DATA_REQUEST: u8 = 0x04;
const SIO_POLL_MODEM_STATUS_REQUEST: u8 = 0x05;
const SIO_SET_EVENT_CHAR_REQUEST: u8 = 0x06;
const SIO_SET_ERROR_CHAR_REQUEST: u8 = 0x07;
const SIO_SET_LATENCY_TIMER_REQUEST: u8 = 0x09;
const SIO_GET_LATENCY_TIMER_REQUEST: u8 = 0x0A;
const SIO_SET_BITMODE_REQUEST: u8 = 0x0B;
const SIO_READ_PINS_REQUEST: u8 = 0x0C;
const SIO_READ_EEPROM_REQUEST: u8 = 0x90;
const SIO_WRITE_EEPROM_REQUEST: u8 = 0x91;
const SIO_ERASE_EEPROM_REQUEST: u8 = 0x92;

const SIO_RESET_SIO: u16 = 0;
const SIO_RESET_PURGE_RX: u16 = 1;
const SIO_RESET_PURGE_TX: u16 = 2;

const SIO_XON_XOFF_HS: u16 = 0x4 << 8;

const SIO_SET_DTR_MASK: u16 = 0x1;
const SIO_SET_DTR_HIGH: u16 = 1 | (SIO_SET_DTR_MASK << 8);
const SIO_SET_DTR_LOW: u16 = SIO_SET_DTR_MASK << 8;
const SIO_SET_RTS_MASK: u16 = 0x2;
const SIO_SET_RTS_HIGH: u16 = 2 | (SIO_SET_RTS_MASK << 8);
const SIO_SET_RTS_LOW: u16 = SIO_SET_RTS_MASK << 8;

const FTDI_DEVICE_OUT_REQTYPE: u8 =
    rusb::request_type(Direction::Out, RequestType::Vendor, Recipient::Device);
const FTDI_DEVICE_IN_REQTYPE: u8 =
    rusb::request_type(Direction::In, RequestType::Vendor, Recipient::Device);

pub struct FtdiLibUsb {
    usb: UsbDevice,
    interface_type: PortInterfaceType,
    chip_type: ChipType,
    bitbang_enabled: bool,
}

impl FtdiLibUsb {
    pub fn open(dev: &Device<Context>, interface_type: PortInterfaceType) -> Result<Self> {
        let desc = dev.device_descriptor()?;
        let v = desc.device_version();
        let bcd_device = (u16::from(v.major() / 10) << 12)
            | (u16::from(v.major() % 10) << 8)
            | (u16::from(v.minor()) << 4)
            | u16::from(v.sub_minor());

        let chip_type = match bcd_device {
            0x0400 => ChipType::Bm,
            0x0200 if desc.serial_number_string_index().is_none() => ChipType::Bm,
            0x0200 => ChipType::Am,
            0x0500 => ChipType::Ft2232c,
            0x0600 => ChipType::R,
            0x0700 => ChipType::Ft2232h,
            0x0800 => ChipType::Ft4232h,
            0x0900 => ChipType::Ft232h,
            0x1000 => ChipType::Ft230x,
            other => {
                return Err(InterfaceError::LibUsb {
                    message: format!("Unknown bcdDevice: 0x{other:04X}"),
                    code: -8,
                });
            }
        };

        let usb = UsbDevice::open(
            dev,
            interface_type.interface_number(),
            interface_type.in_endpoint(),
            interface_type.out_endpoint(),
            DetachMode::AutoDetachReattachSioModule,
        )?;

        let mut ftdi = Self {
            usb,
            interface_type,
            chip_type,
            bitbang_enabled: false,
        };

        ftdi.usb_reset()?;
        ftdi.set_baudrate(1_000_000)?;
        let max_packet = match ftdi.chip_type {
            ChipType::Ft2232h | ChipType::Ft4232h | ChipType::Ft232h => 512,
            _ => 64,
        };
        ftdi.usb.max_packet_size = ftdi.usb.max_packet_size.min(max_packet);
        ftdi.set_line_property(LineDatabit::Bits8, LineStopbit::StopBit1, LineParity::None)?;
        ftdi.set_flow_ctrl(FlowControl::DisableFlowCtrl)?;

        Ok(ftdi)
    }

    pub fn chip_type(&self) -> ChipType {
        self.chip_type
    }

    pub fn interface_type(&self) -> PortInterfaceType {
        self.interface_type
    }

    fn usb_purge_rx_buffer(&mut self) -> Result<()> {
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_RESET_REQUEST,
            SIO_RESET_PURGE_RX,
            self.interface_type.index(),
            &[],
            timeout,
        )?;
        self.usb.reset_read_buffer();
        Ok(())
    }

    fn usb_purge_tx_buffer(&mut self) -> Result<()> {
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_RESET_REQUEST,
            SIO_RESET_PURGE_TX,
            self.interface_type.index(),
            &[],
            timeout,
        )?;
        Ok(())
    }

    pub fn set_line_property(
        &mut self,
        bits: LineDatabit,
        sbit: LineStopbit,
        parity: LineParity,
    ) -> Result<()> {
        self.set_line_property_with_break(bits, sbit, parity, LineBreak::BreakOff)
    }

    pub fn set_line_property_with_break(
        &mut self,
        bits: LineDatabit,
        sbit: LineStopbit,
        parity: LineParity,
        break_type: LineBreak,
    ) -> Result<()> {
        let mut value: u16 = bits.bits();
        value |= match parity {
            LineParity::None => 0x00 << 8,
            LineParity::Odd => 0x01 << 8,
            LineParity::Even => 0x02 << 8,
            LineParity::Mark => 0x03 << 8,
            LineParity::Space => 0x04 << 8,
        };
        value |= match sbit {
            LineStopbit::StopBit1 => 0x00 << 11,
            LineStopbit::StopBit15 => 0x01 << 11,
            LineStopbit::StopBit2 => 0x02 << 11,
        };
        value |= match break_type {
            LineBreak::BreakOff => 0x00 << 14,
            LineBreak::BreakOn => 0x01 << 14,
        };

        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_SET_DATA_REQUEST,
            value,
            self.interface_type.index(),
            &[],
            timeout,
        )?;
        Ok(())
    }

    pub fn disable_bit_mode(&mut self) -> Result<()> {
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_SET_BITMODE_REQUEST,
            0,
            self.interface_type.index(),
            &[],
            timeout,
        )?;
        self.bitbang_enabled = false;
        Ok(())
    }

    pub fn read_pins(&self) -> Result<u8> {
        let mut pins = [0u8; 1];
        let timeout = Duration::from_millis(u64::from(self.usb.read_timeout_ms));
        let n = self.usb.handle.read_control(
            FTDI_DEVICE_IN_REQTYPE,
            SIO_READ_PINS_REQUEST,
            0,
            self.interface_type.index(),
            &mut pins,
            timeout,
        )?;
        if n != 1 {
            return Err(InterfaceError::LibUsb {
                message: "read pins failed".into(),
                code: -1,
            });
        }
        Ok(pins[0])
    }

    pub fn get_latency_timer(&self) -> Result<u8> {
        let mut latency = [0u8; 1];
        let timeout = Duration::from_millis(u64::from(self.usb.read_timeout_ms));
        let n = self.usb.handle.read_control(
            FTDI_DEVICE_IN_REQTYPE,
            SIO_GET_LATENCY_TIMER_REQUEST,
            0,
            self.interface_type.index(),
            &mut latency,
            timeout,
        )?;
        if n != 1 {
            return Err(InterfaceError::LibUsb {
                message: "reading latency timer failed".into(),
                code: -1,
            });
        }
        Ok(latency[0])
    }

    pub fn pull_modem_status(&self) -> Result<u16> {
        let mut status = [0u8; 2];
        let timeout = Duration::from_millis(u64::from(self.usb.read_timeout_ms));
        let n = self.usb.handle.read_control(
            FTDI_DEVICE_IN_REQTYPE,
            SIO_POLL_MODEM_STATUS_REQUEST,
            0,
            self.interface_type.index(),
            &mut status,
            timeout,
        )?;
        if n != 2 {
            return Err(InterfaceError::LibUsb {
                message: "getting modem status failed".into(),
                code: -1,
            });
        }
        Ok(u16::from_le_bytes(status))
    }

    pub fn set_flow_ctrl(&mut self, flowctrl: FlowControl) -> Result<()> {
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_SET_FLOW_CTRL_REQUEST,
            0,
            flowctrl.bytecode() | self.interface_type.index(),
            &[],
            timeout,
        )?;
        Ok(())
    }

    pub fn set_flow_ctrl_xon_xoff(&mut self, xon: u8, xoff: u8) -> Result<()> {
        let xonxoff = u16::from(xon) | (u16::from(xoff) << 8);
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_SET_FLOW_CTRL_REQUEST,
            xonxoff,
            SIO_XON_XOFF_HS | self.interface_type.index(),
            &[],
            timeout,
        )?;
        Ok(())
    }

    pub fn set_dtr(&mut self, state: bool) -> Result<()> {
        let usb_val = if state {
            SIO_SET_DTR_HIGH
        } else {
            SIO_SET_DTR_LOW
        };
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_SET_MODEM_CTRL_REQUEST,
            usb_val,
            self.interface_type.index(),
            &[],
            timeout,
        )?;
        Ok(())
    }

    pub fn set_rts(&mut self, state: bool) -> Result<()> {
        let usb_val = if state {
            SIO_SET_RTS_HIGH
        } else {
            SIO_SET_RTS_LOW
        };
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_SET_MODEM_CTRL_REQUEST,
            usb_val,
            self.interface_type.index(),
            &[],
            timeout,
        )?;
        Ok(())
    }
}

impl Ftdi for FtdiLibUsb {
    fn set_timeouts(&mut self, read_ms: u32, write_ms: u32) -> Result<()> {
        self.usb.read_timeout_ms = read_ms;
        self.usb.write_timeout_ms = write_ms;
        Ok(())
    }

    fn usb_reset(&mut self) -> Result<()> {
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_RESET_REQUEST,
            SIO_RESET_SIO,
            self.interface_type.index(),
            &[],
            timeout,
        )?;
        self.usb.reset_read_buffer();
        Ok(())
    }

    fn set_chars(
        &mut self,
        event_char: u8,
        event_enable: bool,
        error_char: u8,
        error_enable: bool,
    ) -> Result<()> {
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        let mut usb_val = u16::from(event_char);
        if event_enable {
            usb_val |= 1 << 8;
        }
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_SET_EVENT_CHAR_REQUEST,
            usb_val,
            self.interface_type.index(),
            &[],
            timeout,
        )?;

        let mut usb_val = u16::from(error_char);
        if error_enable {
            usb_val |= 1 << 8;
        }
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_SET_ERROR_CHAR_REQUEST,
            usb_val,
            self.interface_type.index(),
            &[],
            timeout,
        )?;
        Ok(())
    }

    fn set_latency_timer(&mut self, time: u8) -> Result<()> {
        if time == 0 {
            return Err(InterfaceError::LibUsb {
                message: "latency out of range. Only valid for 1-255".into(),
                code: -1,
            });
        }
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_SET_LATENCY_TIMER_REQUEST,
            u16::from(time),
            self.interface_type.index(),
            &[],
            timeout,
        )?;
        Ok(())
    }

    fn set_bit_mode(&mut self, pin_direction: u8, bit_mode: BitMode) -> Result<()> {
        let usb_val = u16::from(pin_direction) | (u16::from(bit_mode.mask()) << 8);
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_SET_BITMODE_REQUEST,
            usb_val,
            self.interface_type.index(),
            &[],
            timeout,
        )?;
        self.bitbang_enabled = bit_mode != BitMode::Reset;
        Ok(())
    }

    fn write_data(&mut self, data: &[u8]) -> Result<usize> {
        self.usb.write_data(data)
    }

    fn read_data(&mut self, data: &mut [u8]) -> Result<usize> {
        let packet_size = self.usb.max_packet_size;
        if packet_size == 0 {
            return Err(InterfaceError::LibUsb {
                message: "max_packet_size is bogus (zero)".into(),
                code: -1,
            });
        }

        let rem = self.usb.read_remaining();
        if data.len() <= rem {
            data.copy_from_slice(
                &self.usb.read_buffer[self.usb.read_pos..self.usb.read_pos + data.len()],
            );
            self.usb.read_pos += data.len();
            return Ok(data.len());
        }

        let mut offset = 0;
        if rem != 0 {
            data[..rem]
                .copy_from_slice(&self.usb.read_buffer[self.usb.read_pos..self.usb.read_len]);
            offset += rem;
            self.usb.reset_read_buffer();
        }

        let timeout = Duration::from_millis(u64::from(self.usb.read_timeout_ms));
        while offset < data.len() {
            let actual_length = self.usb.handle.read_bulk(
                self.usb.out_endpoint,
                &mut self.usb.read_buffer,
                timeout,
            )?;

            let payload_len =
                strip_ftdi_status_bytes(&mut self.usb.read_buffer[..actual_length], packet_size);
            if payload_len == 0 {
                self.usb.reset_read_buffer();
                return Ok(offset);
            }

            self.usb.read_pos = 0;
            self.usb.read_len = payload_len;

            let needed = data.len() - offset;
            let copy_len = payload_len.min(needed);
            data[offset..offset + copy_len].copy_from_slice(&self.usb.read_buffer[..copy_len]);
            self.usb.read_pos = copy_len;
            offset += copy_len;
            if offset == data.len() {
                return Ok(offset);
            }
        }

        Ok(offset)
    }

    fn read_data_with_timeout(&mut self, data: &mut [u8]) -> Result<usize> {
        let mut offset = 0;
        let start = Instant::now();
        let timeout = Duration::from_millis(u64::from(self.usb.read_timeout_ms));
        while offset < data.len() {
            let ct = <Self as Ftdi>::read_data(self, &mut data[offset..])?;
            offset += ct;
            if offset < data.len() && start.elapsed() > timeout {
                return Ok(offset);
            }
        }
        Ok(data.len())
    }

    fn usb_purge_buffers(&mut self) -> Result<()> {
        self.usb_purge_rx_buffer()?;
        self.usb_purge_tx_buffer()?;
        Ok(())
    }

    fn read_eeprom(&mut self) -> Result<String> {
        let mut bytes = Vec::with_capacity(2048);
        let timeout = Duration::from_millis(u64::from(self.usb.read_timeout_ms));
        for i in 0..1024u16 {
            let mut word_buf = [0u8; 2];
            self.usb.handle.read_control(
                FTDI_DEVICE_IN_REQTYPE,
                SIO_READ_EEPROM_REQUEST,
                0,
                i,
                &mut word_buf,
                timeout,
            )?;
            let word = u16::from_le_bytes(word_buf);
            bytes.extend_from_slice(&word.to_be_bytes());
        }
        Ok(STANDARD.encode(&bytes))
    }

    fn program_eeprom(&mut self, data: &str) -> Result<()> {
        Log::println("Programming EEPROM:");
        let decoded = STANDARD.decode(data)?;
        if decoded.len() < 2048 {
            return Err(InterfaceError::InvalidArgument(format!(
                "EEPROM image too short: {} bytes (expected 2048)",
                decoded.len()
            )));
        }

        Log::println("Erasing...");
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_ERASE_EEPROM_REQUEST,
            0,
            0,
            &[],
            timeout,
        )?;

        Log::progress_bar("Writing...", 1024, |bar| -> Result<()> {
            for i in 0..1024u16 {
                let offset = usize::from(i) * 2;
                let value = u16::from_be_bytes([decoded[offset], decoded[offset + 1]]);
                self.usb.handle.write_control(
                    FTDI_DEVICE_OUT_REQTYPE,
                    SIO_WRITE_EEPROM_REQUEST,
                    value,
                    i,
                    &[],
                    timeout,
                )?;
                bar.step();
            }
            Ok(())
        })?;
        Log::success("Done.");
        Ok(())
    }
}

impl SerialDevice for FtdiLibUsb {
    fn set_baudrate(&mut self, baud: u32) -> Result<u32> {
        let mut baudrate = baud as i64;
        if self.bitbang_enabled {
            baudrate *= 4;
        }
        let res =
            convert_baudrate(baudrate, self.chip_type, self.interface_type).ok_or_else(|| {
                InterfaceError::LibUsb {
                    message: "Silly baudrate <= 0.".into(),
                    code: -1,
                }
            })?;
        if res.best_baud <= 0 {
            return Err(InterfaceError::LibUsb {
                message: "Silly baudrate <= 0.".into(),
                code: -1,
            });
        }
        if (res.best_baud as i64) * 2 < baudrate {
            return Err(InterfaceError::LibUsb {
                message: "Unsupported baudrate.".into(),
                code: -1,
            });
        }
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_SET_BAUDRATE_REQUEST,
            res.value,
            res.index,
            &[],
            timeout,
        )?;
        Ok(res.best_baud as u32)
    }

    fn set_dtr_rts(&mut self, dtr: bool, rts: bool) -> Result<()> {
        let mut usb_val = if dtr {
            SIO_SET_DTR_HIGH
        } else {
            SIO_SET_DTR_LOW
        };
        usb_val |= if rts {
            SIO_SET_RTS_HIGH
        } else {
            SIO_SET_RTS_LOW
        };
        let timeout = Duration::from_millis(u64::from(self.usb.write_timeout_ms));
        self.usb.handle.write_control(
            FTDI_DEVICE_OUT_REQTYPE,
            SIO_SET_MODEM_CTRL_REQUEST,
            usb_val,
            self.interface_type.index(),
            &[],
            timeout,
        )?;
        Ok(())
    }

    fn set_timeouts(&mut self, read_ms: u32, write_ms: u32) -> Result<()> {
        <Self as Ftdi>::set_timeouts(self, read_ms, write_ms)
    }

    fn write_data(&mut self, data: &[u8]) -> Result<usize> {
        <Self as Ftdi>::write_data(self, data)
    }

    fn read_data_with_timeout(&mut self, data: &mut [u8]) -> Result<usize> {
        <Self as Ftdi>::read_data_with_timeout(self, data)
    }

    fn read_data(&mut self, data: &mut [u8]) -> Result<usize> {
        <Self as Ftdi>::read_data(self, data)
    }

    fn flush_read_buffer(&mut self) -> Result<()> {
        self.usb.flush_read_buffer();
        Ok(())
    }
}

/// Strips the 2-byte FTDI modem/line status header from each USB packet in `buf` in-place,
/// returning the total number of payload bytes compacted at the start of `buf`.
pub(crate) fn strip_ftdi_status_bytes(buf: &mut [u8], packet_size: usize) -> usize {
    if buf.len() <= 2 || packet_size <= 2 {
        return 0;
    }
    let mut write_pos = 0usize;
    let mut read_pos = 0usize;
    while read_pos < buf.len() {
        let chunk_end = (read_pos + packet_size).min(buf.len());
        let chunk_len = chunk_end - read_pos;
        if chunk_len > 2 {
            let payload_len = chunk_len - 2;
            buf.copy_within(read_pos + 2..chunk_end, write_pos);
            write_pos += payload_len;
        }
        read_pos = chunk_end;
    }
    write_pos
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BaudCalcResults {
    pub best_baud: i32,
    pub encoded_divisor: u64,
    pub index: u16,
    pub value: u16,
}

fn to_clk_bits_am(baudrate: i64) -> BaudCalcResults {
    const FRAC_CODE: [u64; 8] = [0, 3, 2, 4, 1, 5, 6, 7];
    const AM_ADJUST_UP: [i64; 8] = [0, 0, 0, 1, 0, 3, 2, 1];
    const AM_ADJUST_DN: [i64; 8] = [0, 0, 0, 1, 0, 1, 2, 3];

    let mut divisor = 24_000_000i64 / baudrate;
    divisor -= AM_ADJUST_DN[(divisor & 7) as usize];

    let mut best_divisor = 0i64;
    let mut best_baud = 0i64;
    let mut best_baud_diff = 0i64;

    for i in 0..=1 {
        let mut try_divisor = divisor + i;
        if try_divisor <= 8 {
            try_divisor = 8;
        } else if divisor < 16 {
            try_divisor = 16;
        } else {
            try_divisor += AM_ADJUST_UP[(try_divisor & 7) as usize];
            if try_divisor > 0x1FFF8 {
                try_divisor = 0x1FFF8;
            }
        }
        let baud_estimate = (24_000_000i64 + try_divisor / 2) / try_divisor;
        let baud_diff = (baud_estimate - baudrate).abs();
        if i == 0 || baud_diff < best_baud_diff {
            best_divisor = try_divisor;
            best_baud = baud_estimate;
            best_baud_diff = baud_diff;
            if baud_diff == 0 {
                break;
            }
        }
    }

    let mut encoded_divisor =
        ((best_divisor as u64) >> 3) | (FRAC_CODE[(best_divisor & 7) as usize] << 14);
    if encoded_divisor == 1 {
        encoded_divisor = 0;
    } else if encoded_divisor == 0x4001 {
        encoded_divisor = 1;
    }

    BaudCalcResults {
        best_baud: best_baud as i32,
        encoded_divisor,
        index: 0,
        value: 0,
    }
}

fn to_clk_bits(baudrate: i64, clk: i64, clk_div: i64) -> BaudCalcResults {
    const FRAC_CODE: [u64; 8] = [0, 3, 2, 4, 1, 5, 6, 7];
    let best_baud: i64;
    let encoded_divisor: u64;

    if baudrate >= clk / clk_div {
        encoded_divisor = 0;
        best_baud = clk / clk_div;
    } else if baudrate >= clk / (clk_div + clk_div / 2) {
        encoded_divisor = 1;
        best_baud = clk / (clk_div + clk_div / 2);
    } else if baudrate >= clk / (2 * clk_div) {
        encoded_divisor = 2;
        best_baud = clk / (2 * clk_div);
    } else {
        let divisor = clk * 16 / clk_div / baudrate;
        let mut best_divisor = if (divisor & 1) == 1 {
            divisor / 2 + 1
        } else {
            divisor / 2
        };
        if best_divisor > 0x20000 {
            best_divisor = 0x1ffff;
        }
        let raw_baud = clk * 16 / clk_div / best_divisor;
        best_baud = if (raw_baud & 1) == 1 {
            raw_baud / 2 + 1
        } else {
            raw_baud / 2
        };
        encoded_divisor =
            ((best_divisor as u64) >> 3) | (FRAC_CODE[(best_divisor & 0x7) as usize] << 14);
    }

    BaudCalcResults {
        best_baud: best_baud as i32,
        encoded_divisor,
        index: 0,
        value: 0,
    }
}

pub(crate) fn convert_baudrate(
    baudrate: i64,
    chip_type: ChipType,
    interface_type: PortInterfaceType,
) -> Option<BaudCalcResults> {
    if baudrate <= 0 {
        return None;
    }
    const H_CLK: i64 = 120_000_000;
    const C_CLK: i64 = 48_000_000;

    let mut res = match chip_type {
        ChipType::Ft2232h | ChipType::Ft4232h | ChipType::Ft232h => {
            if baudrate * 10 > H_CLK / 0x3fff {
                let mut r = to_clk_bits(baudrate, H_CLK, 10);
                r.encoded_divisor |= 0x20000;
                r
            } else {
                to_clk_bits(baudrate, C_CLK, 16)
            }
        }
        ChipType::Bm | ChipType::Ft2232c | ChipType::R | ChipType::Ft230x => {
            to_clk_bits(baudrate, C_CLK, 16)
        }
        ChipType::Am => to_clk_bits_am(baudrate),
    };

    res.value = (res.encoded_divisor & 0xFFFF) as u16;
    res.index = match chip_type {
        ChipType::Ft2232h | ChipType::Ft4232h | ChipType::Ft232h => {
            (((res.encoded_divisor >> 8) as u16) & 0xFF00) | interface_type.index()
        }
        _ => (res.encoded_divisor >> 16) as u16,
    };

    Some(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_status_bytes_handles_empty_short_and_degenerate_packet_sizes() {
        let mut empty = [];
        assert_eq!(strip_ftdi_status_bytes(&mut empty, 512), 0);

        let mut one_byte = [0x01];
        assert_eq!(strip_ftdi_status_bytes(&mut one_byte, 512), 0);

        let mut status_only = [0x01, 0x60];
        assert_eq!(strip_ftdi_status_bytes(&mut status_only, 512), 0);

        let mut packet_too_small = [0x01, 0x60, 0xAA, 0xBB];
        assert_eq!(strip_ftdi_status_bytes(&mut packet_too_small, 2), 0);
        assert_eq!(strip_ftdi_status_bytes(&mut packet_too_small, 0), 0);
    }

    #[test]
    fn strip_status_bytes_strips_single_exact_multiple_and_multiple_packets() {
        // Single packet with 2 status bytes + 4 payload bytes
        let mut single = [0x01, 0x60, 0xAA, 0xBB, 0xCC, 0xDD];
        let len = strip_ftdi_status_bytes(&mut single, 512);
        assert_eq!(len, 4);
        assert_eq!(&single[..len], &[0xAA, 0xBB, 0xCC, 0xDD]);

        // Exact multiple of packet_size = 6 (2 packets of 6 bytes -> 8 payload bytes)
        let mut exact = [0x01, 0x60, 1, 2, 3, 4, 0x01, 0x60, 5, 6, 7, 8];
        let len = strip_ftdi_status_bytes(&mut exact, 6);
        assert_eq!(len, 8);
        assert_eq!(&exact[..len], &[1, 2, 3, 4, 5, 6, 7, 8]);

        // Multi-packet with packet_size = 8:
        let mut multi = [
            0x01, 0x60, 1, 2, 3, 4, 5, 6, 0x01, 0x60, 7, 8, 9, 10, 11, 12, 0x01, 0x60, 13, 14,
        ];
        let len = strip_ftdi_status_bytes(&mut multi, 8);
        assert_eq!(len, 14);
        assert_eq!(
            &multi[..len],
            &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14]
        );

        // Trailing status-only packet
        let mut trailing_status = [0x01, 0x60, 1, 2, 3, 4, 5, 6, 0x01, 0x60];
        let len = strip_ftdi_status_bytes(&mut trailing_status, 8);
        assert_eq!(len, 6);
        assert_eq!(&trailing_status[..len], &[1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn convert_baudrate_computes_expected_divisors_across_chips_and_edges() {
        assert!(convert_baudrate(0, ChipType::Ft2232h, PortInterfaceType::InterfaceA).is_none());
        assert!(convert_baudrate(-10, ChipType::Ft2232h, PortInterfaceType::InterfaceA).is_none());

        let r1m =
            convert_baudrate(1_000_000, ChipType::Ft2232h, PortInterfaceType::InterfaceB).unwrap();
        assert_eq!(r1m.best_baud, 1_000_000);
        assert_eq!(r1m.index & 0x00FF, PortInterfaceType::InterfaceB.index());
        assert_ne!(r1m.encoded_divisor & 0x20000, 0);

        // Low baud on H-series falls back to C_CLK path (no 0x20000 bit).
        let r300_h =
            convert_baudrate(300, ChipType::Ft4232h, PortInterfaceType::InterfaceC).unwrap();
        assert_eq!(r300_h.best_baud, 300);
        assert_eq!(r300_h.encoded_divisor & 0x20000, 0);
        assert_eq!(r300_h.index & 0x00FF, PortInterfaceType::InterfaceC.index());

        // Top-end clamped baud on H-series (12MHz max) and C-series (3MHz max).
        let rmax_h =
            convert_baudrate(20_000_000, ChipType::Ft232h, PortInterfaceType::InterfaceA).unwrap();
        assert_eq!(rmax_h.best_baud, 12_000_000);
        let rmax_c =
            convert_baudrate(5_000_000, ChipType::Ft2232c, PortInterfaceType::InterfaceA).unwrap();
        assert_eq!(rmax_c.best_baud, 3_000_000);
        let rmid_c =
            convert_baudrate(2_000_000, ChipType::R, PortInterfaceType::InterfaceAny).unwrap();
        assert_eq!(rmid_c.best_baud, 2_000_000);
        let r1_5m_c =
            convert_baudrate(1_500_000, ChipType::Ft230x, PortInterfaceType::InterfaceAny).unwrap();
        assert_eq!(r1_5m_c.best_baud, 1_500_000);

        // Extremely low baud hits max divisor clamp (0x1FFFF) without panic.
        let rmin_c = convert_baudrate(1, ChipType::Bm, PortInterfaceType::InterfaceAny).unwrap();
        assert!(rmin_c.best_baud > 0);

        // AM chip high, mid, and very low baud edges.
        let r_am_hi =
            convert_baudrate(3_000_000, ChipType::Am, PortInterfaceType::InterfaceAny).unwrap();
        assert_eq!(r_am_hi.best_baud, 3_000_000);
        let r_am_low =
            convert_baudrate(100, ChipType::Am, PortInterfaceType::InterfaceAny).unwrap();
        assert!(r_am_low.best_baud > 0);

        let r115200 =
            convert_baudrate(115_200, ChipType::Ft2232h, PortInterfaceType::InterfaceA).unwrap();
        assert!((r115200.best_baud - 115_200).abs() < 200);

        let r9600_bm =
            convert_baudrate(9600, ChipType::Bm, PortInterfaceType::InterfaceAny).unwrap();
        assert_eq!(r9600_bm.best_baud, 9600);

        let r9600_am =
            convert_baudrate(9600, ChipType::Am, PortInterfaceType::InterfaceAny).unwrap();
        assert_eq!(r9600_am.best_baud, 9600);
    }
}
