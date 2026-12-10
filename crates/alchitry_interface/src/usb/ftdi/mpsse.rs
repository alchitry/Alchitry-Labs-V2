use std::time::{Duration, Instant};

use crate::error::{InterfaceError, Result};
use crate::usb::ftdi::Ftdi;
use crate::usb::ftdi::enums::{BitMode, MpsseCommand};

pub struct Mpsse {
    pub(crate) ftdi: Box<dyn Ftdi>,
}

impl Mpsse {
    pub fn new(ftdi: Box<dyn Ftdi>) -> Self {
        Self { ftdi }
    }

    pub fn ftdi(&self) -> &dyn Ftdi {
        self.ftdi.as_ref()
    }

    pub fn ftdi_mut(&mut self) -> &mut dyn Ftdi {
        self.ftdi.as_mut()
    }

    pub fn into_ftdi(self) -> Box<dyn Ftdi> {
        self.ftdi
    }

    pub fn init(&mut self) -> Result<()> {
        self.ftdi.usb_reset()?;
        self.ftdi.set_chars(0, false, 0, false)?;
        self.ftdi.set_latency_timer(16)?;
        self.ftdi.set_bit_mode(0, BitMode::Reset)?;
        self.ftdi.set_bit_mode(0, BitMode::Mpsse)?;
        std::thread::sleep(Duration::from_millis(100));
        if !self.sync_mpsse()? {
            return Err(InterfaceError::Mpsse("failed to sync with MPSSE".into()));
        }
        Ok(())
    }

    fn sync_mpsse(&mut self) -> Result<bool> {
        self.ftdi.write_data(&[0xAA])?;
        std::thread::sleep(Duration::from_millis(1000));
        let mut data = [0u8; 8];
        let mut read = 0usize;
        let start = Instant::now();
        while read == 0 {
            read = self.ftdi.read_data(&mut data)?;
            if read == 0 {
                if start.elapsed() > Duration::from_secs(5) {
                    return Ok(false);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        for i in 0..read.saturating_sub(1) {
            if data[i] == 0xFA && data[i + 1] == 0xAA {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn set_freq(&mut self, freq: f64) -> Result<()> {
        let clock_divisor = ((30.0 / (freq / 1_000_000.0)) - 1.0).clamp(0.0, 65535.0) as u32;
        self.ftdi.write_data(&[
            MpsseCommand::SetClkDiv.command(),
            (clock_divisor & 0xFF) as u8,
            ((clock_divisor >> 8) & 0xFF) as u8,
        ])?;
        Ok(())
    }
}
