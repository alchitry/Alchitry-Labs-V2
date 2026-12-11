use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::error::{InterfaceError, Result};
use crate::log::Log;
use crate::usb::ftdi::Ftdi;
use crate::usb::ftdi::d2xx::{
    D2xx, D2xxHandle, FT_FLOW_NONE, FT_PARITY_NONE, FT_PURGE_RX, FT_PURGE_TX,
};
use crate::usb::ftdi::enums::BitMode;
use crate::usb::serial::SerialDevice;

pub struct FtdiD2xx {
    handle: Option<D2xxHandle>,
    read_timeout_ms: u32,
    write_timeout_ms: u32,
}

impl FtdiD2xx {
    pub fn new(handle: D2xxHandle) -> Result<Self> {
        D2xx::set_data_characteristics(&handle, 8, 0, FT_PARITY_NONE)?;
        D2xx::set_flow_control(&handle, FT_FLOW_NONE, 0, 0)?;
        D2xx::set_latency_timer(&handle, 1)?;
        Ok(Self {
            handle: Some(handle),
            read_timeout_ms: 0,
            write_timeout_ms: 0,
        })
    }

    fn handle_ref(&self) -> Result<&D2xxHandle> {
        self.handle
            .as_ref()
            .ok_or_else(|| InterfaceError::DeviceNotFound("D2XX handle already closed".into()))
    }

    pub fn handle(&self) -> Option<&D2xxHandle> {
        self.handle.as_ref()
    }

    pub fn timeouts(&self) -> (u32, u32) {
        (self.read_timeout_ms, self.write_timeout_ms)
    }

    pub fn close(mut self) -> Result<()> {
        if let Some(handle) = self.handle.take() {
            D2xx::close(handle)?;
        }
        Ok(())
    }
}

impl Drop for FtdiD2xx {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = D2xx::close(handle);
        }
    }
}

impl Ftdi for FtdiD2xx {
    fn set_timeouts(&mut self, read_ms: u32, write_ms: u32) -> Result<()> {
        self.read_timeout_ms = read_ms;
        self.write_timeout_ms = write_ms;
        D2xx::set_timeouts(self.handle_ref()?, read_ms, write_ms)
    }

    fn usb_reset(&mut self) -> Result<()> {
        D2xx::reset_device(self.handle_ref()?)
    }

    fn set_chars(
        &mut self,
        event_char: u8,
        event_enable: bool,
        error_char: u8,
        error_enable: bool,
    ) -> Result<()> {
        D2xx::set_chars(
            self.handle_ref()?,
            event_char,
            u8::from(event_enable),
            error_char,
            u8::from(error_enable),
        )
    }

    fn set_latency_timer(&mut self, time: u8) -> Result<()> {
        D2xx::set_latency_timer(self.handle_ref()?, time)
    }

    fn set_bit_mode(&mut self, pin_direction: u8, bit_mode: BitMode) -> Result<()> {
        D2xx::set_bit_mode(self.handle_ref()?, pin_direction, bit_mode.mask())
    }

    fn write_data(&mut self, data: &[u8]) -> Result<usize> {
        D2xx::write(self.handle_ref()?, data)
    }

    fn read_data(&mut self, data: &mut [u8]) -> Result<usize> {
        let handle = self.handle_ref()?;
        let queue = D2xx::get_queue_status(handle)? as usize;
        let bytes_to_read = queue.min(data.len());
        if bytes_to_read == 0 {
            return Ok(0);
        }
        D2xx::read(handle, &mut data[..bytes_to_read])
    }

    fn read_data_with_timeout(&mut self, data: &mut [u8]) -> Result<usize> {
        D2xx::read(self.handle_ref()?, data)
    }

    fn usb_purge_buffers(&mut self) -> Result<()> {
        D2xx::purge(self.handle_ref()?, FT_PURGE_RX | FT_PURGE_TX)
    }

    fn read_eeprom(&mut self) -> Result<String> {
        let handle = self.handle_ref()?;
        let mut bytes = Vec::with_capacity(2048);
        for i in 0..1024u32 {
            let word = D2xx::read_ee(handle, i)?;
            bytes.extend_from_slice(&word.to_be_bytes());
        }
        Ok(STANDARD.encode(&bytes))
    }

    fn program_eeprom(&mut self, data: &str) -> Result<()> {
        let decoded = STANDARD.decode(data)?;
        if decoded.len() < 2048 {
            return Err(InterfaceError::InvalidArgument(format!(
                "EEPROM image too short: {} bytes (expected 2048)",
                decoded.len()
            )));
        }
        let handle = self
            .handle
            .as_ref()
            .ok_or_else(|| InterfaceError::DeviceNotFound("D2XX handle already closed".into()))?;
        Log::println("Programming EEPROM:");
        Log::println("Erasing...");
        D2xx::erase_ee(handle)?;
        Log::progress_bar("Writing...", 1024, |bar| -> Result<()> {
            for i in 0..1024u32 {
                let offset = (i as usize) * 2;
                let word = u16::from_be_bytes([decoded[offset], decoded[offset + 1]]);
                D2xx::write_ee(handle, i, word)?;
                bar.step();
            }
            Ok(())
        })?;
        Log::success("Done.");
        Ok(())
    }
}

impl SerialDevice for FtdiD2xx {
    fn set_baudrate(&mut self, baud: u32) -> Result<u32> {
        D2xx::set_baud_rate(self.handle_ref()?, baud)?;
        Ok(baud)
    }

    fn set_dtr_rts(&mut self, dtr: bool, rts: bool) -> Result<()> {
        let handle = self.handle_ref()?;
        D2xx::set_dtr(handle, dtr)?;
        D2xx::set_rts(handle, rts)?;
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
        let handle = self.handle_ref()?;
        D2xx::purge(handle, FT_PURGE_RX)?;
        loop {
            let queue = D2xx::get_queue_status(handle)? as usize;
            if queue == 0 {
                break;
            }
            let mut buf = vec![0u8; queue];
            D2xx::read(handle, &mut buf)?;
        }
        Ok(())
    }
}
