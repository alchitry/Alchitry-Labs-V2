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
        self.ftdi.sleep(Duration::from_millis(100));
        if !self.sync_mpsse()? {
            return Err(InterfaceError::Mpsse("failed to sync with MPSSE".into()));
        }
        Ok(())
    }

    fn sync_mpsse(&mut self) -> Result<bool> {
        self.ftdi.write_data(&[0xAA])?;
        self.ftdi.sleep(Duration::from_millis(1000));
        let mut data = [0u8; 8];
        let mut read = 0usize;
        let start = Instant::now();
        while read == 0 {
            read = self.ftdi.read_data(&mut data)?;
            if read == 0 {
                if start.elapsed() > Duration::from_secs(5) {
                    return Ok(false);
                }
                self.ftdi.sleep(Duration::from_millis(1));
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

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use crate::error::{InterfaceError, Result};
    use crate::usb::ftdi::Ftdi;
    use crate::usb::ftdi::enums::{BitMode, MpsseCommand};

    use super::Mpsse;

    #[derive(Default)]
    struct StubState {
        writes: Vec<Vec<u8>>,
        reads: VecDeque<u8>,
    }

    struct StubFtdi(Arc<Mutex<StubState>>);

    impl Ftdi for StubFtdi {
        fn set_timeouts(&mut self, _: u32, _: u32) -> Result<()> {
            Ok(())
        }
        fn usb_reset(&mut self) -> Result<()> {
            Ok(())
        }
        fn set_chars(&mut self, _: u8, _: bool, _: u8, _: bool) -> Result<()> {
            Ok(())
        }
        fn set_latency_timer(&mut self, _: u8) -> Result<()> {
            Ok(())
        }
        fn set_bit_mode(&mut self, _: u8, _: BitMode) -> Result<()> {
            Ok(())
        }
        fn write_data(&mut self, data: &[u8]) -> Result<usize> {
            self.0.lock().unwrap().writes.push(data.to_vec());
            Ok(data.len())
        }
        fn read_data(&mut self, data: &mut [u8]) -> Result<usize> {
            let mut st = self.0.lock().unwrap();
            let n = data.len().min(st.reads.len());
            for slot in data.iter_mut().take(n) {
                *slot = st.reads.pop_front().unwrap();
            }
            Ok(n)
        }
        fn read_data_with_timeout(&mut self, data: &mut [u8]) -> Result<usize> {
            self.read_data(data)
        }
        fn usb_purge_buffers(&mut self) -> Result<()> {
            Ok(())
        }
        fn read_eeprom(&mut self) -> Result<String> {
            Ok(String::new())
        }
        fn program_eeprom(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn sleep(&self, _: std::time::Duration) {}
    }

    #[test]
    fn set_freq_computes_divisors_and_clamps_bounds() {
        let state = Arc::new(Mutex::new(StubState::default()));
        let mut mpsse = Mpsse::new(Box::new(StubFtdi(Arc::clone(&state))));

        mpsse.set_freq(30_000_000.0).unwrap(); // divisor 0
        mpsse.set_freq(1_000_000.0).unwrap(); // divisor 29
        mpsse.set_freq(100_000_000.0).unwrap(); // clamped to 0
        mpsse.set_freq(1.0).unwrap(); // clamped to 65535

        assert_eq!(
            state.lock().unwrap().writes,
            vec![
                vec![MpsseCommand::SetClkDiv.command(), 0, 0],
                vec![MpsseCommand::SetClkDiv.command(), 29, 0],
                vec![MpsseCommand::SetClkDiv.command(), 0, 0],
                vec![MpsseCommand::SetClkDiv.command(), 0xFF, 0xFF],
            ]
        );
    }

    #[test]
    fn init_returns_error_when_sync_mpsse_gets_unexpected_reply() {
        let state = Arc::new(Mutex::new(StubState::default()));
        state.lock().unwrap().reads.extend([0x01, 0x02]);
        let mut mpsse = Mpsse::new(Box::new(StubFtdi(state)));

        let err = mpsse.init().unwrap_err();
        assert!(matches!(err, InterfaceError::Mpsse(ref m) if m.contains("failed to sync")));
    }
}
