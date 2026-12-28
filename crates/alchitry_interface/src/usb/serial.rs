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

impl<T: SerialDevice + ?Sized> SerialDevice for Box<T> {
    fn set_baudrate(&mut self, baud: u32) -> Result<u32> {
        (**self).set_baudrate(baud)
    }

    fn set_dtr_rts(&mut self, dtr: bool, rts: bool) -> Result<()> {
        (**self).set_dtr_rts(dtr, rts)
    }

    fn set_timeouts(&mut self, read_ms: u32, write_ms: u32) -> Result<()> {
        (**self).set_timeouts(read_ms, write_ms)
    }

    fn write_data(&mut self, data: &[u8]) -> Result<usize> {
        (**self).write_data(data)
    }

    fn read_data_with_timeout(&mut self, data: &mut [u8]) -> Result<usize> {
        (**self).read_data_with_timeout(data)
    }

    fn read_data(&mut self, data: &mut [u8]) -> Result<usize> {
        (**self).read_data(data)
    }

    fn flush_read_buffer(&mut self) -> Result<()> {
        (**self).flush_read_buffer()
    }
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
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                    ) =>
                {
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

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io::{self, ErrorKind, Read, Write};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serialport::{ClearBuffer, DataBits, FlowControl, Parity, SerialPort, StopBits};

    use super::{GenericSerial, SerialDevice};

    #[derive(Default)]
    struct MockPortState {
        baud: u32,
        timeout: Duration,
        dtr: bool,
        rts: bool,
        written: Vec<u8>,
        rx: VecDeque<u8>,
        clear_input_calls: usize,
        timeout_on_empty_read: bool,
    }

    struct MockSerialPort(Arc<Mutex<MockPortState>>);

    impl Read for MockSerialPort {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut st = self.0.lock().unwrap();
            if st.rx.is_empty() {
                if st.timeout_on_empty_read {
                    return Err(io::Error::new(ErrorKind::TimedOut, "timed out"));
                }
                return Ok(0);
            }
            let n = buf.len().min(st.rx.len());
            for slot in buf.iter_mut().take(n) {
                *slot = st.rx.pop_front().unwrap();
            }
            Ok(n)
        }
    }

    impl Write for MockSerialPort {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().written.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl SerialPort for MockSerialPort {
        fn name(&self) -> Option<String> {
            Some("mock".to_owned())
        }
        fn baud_rate(&self) -> serialport::Result<u32> {
            Ok(self.0.lock().unwrap().baud)
        }
        fn data_bits(&self) -> serialport::Result<DataBits> {
            Ok(DataBits::Eight)
        }
        fn flow_control(&self) -> serialport::Result<FlowControl> {
            Ok(FlowControl::None)
        }
        fn parity(&self) -> serialport::Result<Parity> {
            Ok(Parity::None)
        }
        fn stop_bits(&self) -> serialport::Result<StopBits> {
            Ok(StopBits::One)
        }
        fn timeout(&self) -> Duration {
            self.0.lock().unwrap().timeout
        }
        fn set_baud_rate(&mut self, baud_rate: u32) -> serialport::Result<()> {
            self.0.lock().unwrap().baud = baud_rate;
            Ok(())
        }
        fn set_data_bits(&mut self, _: DataBits) -> serialport::Result<()> {
            Ok(())
        }
        fn set_flow_control(&mut self, _: FlowControl) -> serialport::Result<()> {
            Ok(())
        }
        fn set_parity(&mut self, _: Parity) -> serialport::Result<()> {
            Ok(())
        }
        fn set_stop_bits(&mut self, _: StopBits) -> serialport::Result<()> {
            Ok(())
        }
        fn set_timeout(&mut self, timeout: Duration) -> serialport::Result<()> {
            self.0.lock().unwrap().timeout = timeout;
            Ok(())
        }
        fn write_request_to_send(&mut self, level: bool) -> serialport::Result<()> {
            self.0.lock().unwrap().rts = level;
            Ok(())
        }
        fn write_data_terminal_ready(&mut self, level: bool) -> serialport::Result<()> {
            self.0.lock().unwrap().dtr = level;
            Ok(())
        }
        fn read_clear_to_send(&mut self) -> serialport::Result<bool> {
            Ok(false)
        }
        fn read_data_set_ready(&mut self) -> serialport::Result<bool> {
            Ok(false)
        }
        fn read_ring_indicator(&mut self) -> serialport::Result<bool> {
            Ok(false)
        }
        fn read_carrier_detect(&mut self) -> serialport::Result<bool> {
            Ok(false)
        }
        fn bytes_to_read(&self) -> serialport::Result<u32> {
            Ok(self.0.lock().unwrap().rx.len() as u32)
        }
        fn bytes_to_write(&self) -> serialport::Result<u32> {
            Ok(0)
        }
        fn clear(&self, buffer_to_clear: ClearBuffer) -> serialport::Result<()> {
            if matches!(buffer_to_clear, ClearBuffer::Input | ClearBuffer::All) {
                self.0.lock().unwrap().clear_input_calls += 1;
            }
            Ok(())
        }
        fn try_clone(&self) -> serialport::Result<Box<dyn SerialPort>> {
            Ok(Box::new(MockSerialPort(Arc::clone(&self.0))))
        }
        fn set_break(&self) -> serialport::Result<()> {
            Ok(())
        }
        fn clear_break(&self) -> serialport::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn generic_serial_delegates_settings_io_timeout_and_flush() {
        let state = Arc::new(Mutex::new(MockPortState::default()));
        let mut serial = GenericSerial::from_port(Box::new(MockSerialPort(Arc::clone(&state))));

        assert_eq!(serial.set_baudrate(115_200).unwrap(), 115_200);
        serial.set_dtr_rts(true, false).unwrap();
        serial.set_timeouts(15, 25).unwrap();
        assert_eq!(serial.write_data(b"hello").unwrap(), 5);

        {
            let st = state.lock().unwrap();
            assert_eq!(st.baud, 115_200);
            assert!(st.dtr);
            assert!(!st.rts);
            assert_eq!(st.timeout, Duration::from_millis(15));
            assert_eq!(st.written, b"hello");
        }

        // read_data returns 0 when bytes_to_read is 0.
        let mut buf = [0u8; 8];
        assert_eq!(serial.read_data(&mut buf).unwrap(), 0);

        // read_data reads available bytes and restores configured timeout.
        state.lock().unwrap().rx.extend(b"abcd");
        assert_eq!(serial.read_data(&mut buf[..2]).unwrap(), 2);
        assert_eq!(&buf[..2], b"ab");
        assert_eq!(state.lock().unwrap().timeout, Duration::from_millis(15));

        // read_data_with_timeout gathers remaining bytes then stops on timeout.
        state.lock().unwrap().timeout_on_empty_read = true;
        let n = serial.read_data_with_timeout(&mut buf).unwrap();
        assert_eq!(n, 2);
        assert_eq!(&buf[..2], b"cd");

        // flush_read_buffer clears input and drains any leftover bytes.
        state.lock().unwrap().rx.extend(b"stale123");
        serial.flush_read_buffer().unwrap();
        assert_eq!(state.lock().unwrap().clear_input_calls, 1);
        assert!(state.lock().unwrap().rx.is_empty());
    }
}
