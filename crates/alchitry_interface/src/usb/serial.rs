use std::io::{ErrorKind, Read, Write};
use std::time::{Duration, Instant};

use serialport::SerialPort;

use crate::error::Result;

pub trait SerialDevice: Send {
    fn set_baudrate(&mut self, baud: u32) -> Result<u32>;
    fn set_dtr_rts(&mut self, dtr: bool, rts: bool) -> Result<()>;
    fn set_timeouts(&mut self, read_ms: u32, write_ms: u32) -> Result<()>;
    fn write_data(&mut self, data: &[u8]) -> Result<usize>;
    fn read_data_with_timeout(&mut self, data: &mut [u8]) -> Result<usize>;
    fn read_data(&mut self, data: &mut [u8]) -> Result<usize>;
    fn flush_read_buffer(&mut self) -> Result<()>;
}

pub struct GenericSerial {
    port: Box<dyn SerialPort>,
    read_timeout_ms: u32,
    write_timeout_ms: u32,
}

impl GenericSerial {
    pub fn open(port_name: &str) -> Result<Self> {
        let read_timeout_ms = 2000;
        let write_timeout_ms = 2000;
        let port = serialport::new(port_name, 9600)
            .timeout(Duration::from_millis(u64::from(read_timeout_ms)))
            .open()?;
        Ok(Self {
            port,
            read_timeout_ms,
            write_timeout_ms,
        })
    }

    pub fn from_port(port: Box<dyn SerialPort>) -> Self {
        Self {
            port,
            read_timeout_ms: 2000,
            write_timeout_ms: 2000,
        }
    }
}

impl SerialDevice for GenericSerial {
    fn set_baudrate(&mut self, baud: u32) -> Result<u32> {
        self.port.set_baud_rate(baud)?;
        Ok(self.port.baud_rate()?)
    }

    fn set_dtr_rts(&mut self, dtr: bool, rts: bool) -> Result<()> {
        self.port.write_data_terminal_ready(dtr)?;
        self.port.write_request_to_send(rts)?;
        Ok(())
    }

    fn set_timeouts(&mut self, read_ms: u32, write_ms: u32) -> Result<()> {
        self.read_timeout_ms = read_ms;
        self.write_timeout_ms = write_ms;
        self.port
            .set_timeout(Duration::from_millis(u64::from(read_ms)))?;
        Ok(())
    }

    fn write_data(&mut self, data: &[u8]) -> Result<usize> {
        let _ = self.write_timeout_ms;
        Ok(self.port.write(data)?)
    }

    fn read_data_with_timeout(&mut self, data: &mut [u8]) -> Result<usize> {
        let mut offset = 0;
        let start = Instant::now();
        let timeout = Duration::from_millis(u64::from(self.read_timeout_ms));
        while offset < data.len() {
            match self.port.read(&mut data[offset..]) {
                Ok(0) => break,
                Ok(n) => offset += n,
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                    if start.elapsed() >= timeout {
                        break;
                    }
                }
                Err(e) => return Err(e.into()),
            }
            if start.elapsed() >= timeout {
                break;
            }
        }
        Ok(offset)
    }

    fn read_data(&mut self, data: &mut [u8]) -> Result<usize> {
        let avail = self.port.bytes_to_read().unwrap_or(0) as usize;
        if avail == 0 {
            return Ok(0);
        }
        let to_read = avail.min(data.len());
        let _ = self.port.set_timeout(Duration::from_millis(1));
        let res = match self.port.read(&mut data[..to_read]) {
            Ok(n) => Ok(n),
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => Ok(0),
            Err(e) => Err(e.into()),
        };
        let _ = self
            .port
            .set_timeout(Duration::from_millis(u64::from(self.read_timeout_ms)));
        res
    }

    fn flush_read_buffer(&mut self) -> Result<()> {
        self.port.clear(serialport::ClearBuffer::Input)?;
        let mut buff = [0u8; 100];
        loop {
            let n = self.read_data(&mut buff)?;
            if n == 0 {
                break;
            }
        }
        Ok(())
    }
}
