//! Wire protocol and client helpers for Alchitry's UART Register Interface (`reg_interface.luc`).

use std::{thread, time::Duration};

use crate::{InterfaceError, Result, SerialDevice};

pub const MAX_BURST_COUNT: usize = 64;

/// Groups a list of register addresses into sorted, deduplicated contiguous inclusive ranges.
pub fn group_contiguous_ranges(addresses: &[u32]) -> Vec<(u32, u32)> {
    if addresses.is_empty() {
        return Vec::new();
    }
    let mut sorted = addresses.to_vec();
    sorted.sort_unstable();
    sorted.dedup();

    let mut ranges = Vec::new();
    let mut start = sorted[0];
    let mut end = sorted[0];
    for &addr in &sorted[1..] {
        if end < u32::MAX && addr == end + 1 {
            end = addr;
        } else {
            ranges.push((start, end));
            start = addr;
            end = addr;
        }
    }
    ranges.push((start, end));
    ranges
}

/// Splits an inclusive `[start, end]` address range into chunks of at most `max_len` registers.
pub fn chunk_range(start: u32, end: u32, max_len: usize) -> Vec<(u32, usize)> {
    assert!(max_len > 0, "max_len must be positive");
    if start > end {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut cursor = u64::from(start);
    let end_u64 = u64::from(end);
    let step = max_len as u64;
    while cursor <= end_u64 {
        let count = (end_u64 - cursor + 1).min(step) as usize;
        chunks.push((cursor as u32, count));
        cursor += count as u64;
    }
    chunks
}

pub fn encode_write_request(address: u32, data: i32) -> [u8; 9] {
    let mut buf = [0u8; 9];
    buf[0] = 1 << 7;
    buf[1..5].copy_from_slice(&address.to_le_bytes());
    buf[5..9].copy_from_slice(&data.to_le_bytes());
    buf
}

pub fn encode_read_request(address: u32) -> [u8; 5] {
    let mut buf = [0u8; 5];
    buf[0] = 0;
    buf[1..5].copy_from_slice(&address.to_le_bytes());
    buf
}

pub fn encode_burst_read_request(address: u32, count: usize) -> [u8; 5] {
    debug_assert!((1..=MAX_BURST_COUNT).contains(&count));
    let mut buf = [0u8; 5];
    buf[0] = (1 << 6) | ((count - 1) as u8);
    buf[1..5].copy_from_slice(&address.to_le_bytes());
    buf
}

fn write_all(device: &mut dyn SerialDevice, data: &[u8]) -> Result<()> {
    let mut offset = 0;
    let mut zero_retries = 0usize;
    while offset < data.len() {
        let written = device.write_data(&data[offset..])?;
        if written == 0 {
            zero_retries += 1;
            if zero_retries >= 50 {
                return Err(InterfaceError::Timeout(
                    "Failed to send register request (write stalled).".to_owned(),
                ));
            }
            thread::sleep(Duration::from_millis(2));
        } else {
            zero_retries = 0;
            offset += written;
        }
    }
    Ok(())
}

pub fn write_register(device: &mut dyn SerialDevice, address: u32, data: i32) -> Result<()> {
    let buf = encode_write_request(address, data);
    write_all(device, &buf)
}

pub fn read_register(device: &mut dyn SerialDevice, address: u32) -> Result<i32> {
    device.flush_read_buffer()?;
    let request = encode_read_request(address);
    write_all(device, &request)?;
    let mut response = [0u8; 4];
    let bytes_read = device.read_data_with_timeout(&mut response)?;
    if bytes_read != response.len() {
        return Err(InterfaceError::Timeout(if bytes_read == 0 {
            format!("Reading register 0x{address:08X} timed out.")
        } else {
            format!(
                "Read {bytes_read} bytes but expected {} bytes from register 0x{address:08X}.",
                response.len()
            )
        }));
    }
    Ok(i32::from_le_bytes(response))
}

pub fn read_registers(device: &mut dyn SerialDevice, start: u32, end: u32) -> Result<Vec<i32>> {
    if start > end {
        return Ok(Vec::new());
    }
    let mut values = Vec::with_capacity((u64::from(end) - u64::from(start) + 1) as usize);
    for (chunk_start, count) in chunk_range(start, end, MAX_BURST_COUNT) {
        device.flush_read_buffer()?;
        let request = encode_burst_read_request(chunk_start, count);
        write_all(device, &request)?;
        let mut response = vec![0u8; 4 * count];
        let bytes_read = device.read_data_with_timeout(&mut response)?;
        if bytes_read != response.len() {
            return Err(InterfaceError::Timeout(if bytes_read == 0 {
                format!("Reading {} bytes timed out.", response.len())
            } else {
                format!(
                    "Read {bytes_read} bytes but expected {} bytes.",
                    response.len()
                )
            }));
        }
        for word in response.as_chunks::<4>().0 {
            values.push(i32::from_le_bytes(*word));
        }
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::{InterfaceError, Result as InterfaceResult, SerialDevice};

    use super::{
        MAX_BURST_COUNT, chunk_range, encode_burst_read_request, encode_read_request,
        encode_write_request, group_contiguous_ranges, read_register, read_registers, write_all,
        write_register,
    };

    struct MockRegisterDevice {
        registers: HashMap<u32, i32>,
        rx_queue: Vec<u8>,
        tx_log: Vec<Vec<u8>>,
        flush_count: usize,
        max_read_len: Option<usize>,
        max_write_chunk: Option<usize>,
        stall_writes: bool,
    }

    impl MockRegisterDevice {
        fn new(registers: impl IntoIterator<Item = (u32, i32)>) -> Self {
            Self {
                registers: registers.into_iter().collect(),
                rx_queue: Vec::new(),
                tx_log: Vec::new(),
                flush_count: 0,
                max_read_len: None,
                max_write_chunk: None,
                stall_writes: false,
            }
        }
    }

    impl SerialDevice for MockRegisterDevice {
        fn set_baudrate(&mut self, baud: u32) -> InterfaceResult<u32> {
            Ok(baud)
        }

        fn set_dtr_rts(&mut self, _: bool, _: bool) -> InterfaceResult<()> {
            Ok(())
        }

        fn set_timeouts(&mut self, _: u32, _: u32) -> InterfaceResult<()> {
            Ok(())
        }

        fn write_data(&mut self, data: &[u8]) -> InterfaceResult<usize> {
            if self.stall_writes {
                return Ok(0);
            }
            if let Some(chunk) = self.max_write_chunk {
                let n = data.len().min(chunk);
                self.tx_log.push(data[..n].to_vec());
                return Ok(n);
            }
            self.tx_log.push(data.to_vec());
            let cmd = data[0];
            let is_write = (cmd & 0x80) != 0;
            let increment = (cmd & 0x40) != 0;
            let count = usize::from(cmd & 0x3F) + 1;
            let addr = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
            if is_write {
                let value = i32::from_le_bytes([data[5], data[6], data[7], data[8]]);
                self.registers.insert(addr, value);
            } else {
                for offset in 0..count {
                    let target = if increment {
                        addr.wrapping_add(offset as u32)
                    } else {
                        addr
                    };
                    let val = self.registers.get(&target).copied().unwrap_or(0);
                    self.rx_queue.extend_from_slice(&val.to_le_bytes());
                }
            }
            Ok(data.len())
        }

        fn read_data_with_timeout(&mut self, data: &mut [u8]) -> InterfaceResult<usize> {
            let cap = self
                .max_read_len
                .map_or(data.len(), |limit| data.len().min(limit));
            let n = cap.min(self.rx_queue.len());
            data[..n].copy_from_slice(&self.rx_queue[..n]);
            self.rx_queue.drain(..n);
            Ok(n)
        }

        fn read_data(&mut self, data: &mut [u8]) -> InterfaceResult<usize> {
            self.read_data_with_timeout(data)
        }

        fn flush_read_buffer(&mut self) -> InterfaceResult<()> {
            self.flush_count += 1;
            self.rx_queue.clear();
            Ok(())
        }
    }

    #[test]
    fn groups_and_chunks_ranges_safely() {
        assert!(group_contiguous_ranges(&[]).is_empty());
        assert_eq!(
            group_contiguous_ranges(&[5, 2, 0, 1, 2, 6, u32::MAX]),
            vec![(0, 2), (5, 6), (u32::MAX, u32::MAX)]
        );
        assert!(chunk_range(10, 5, MAX_BURST_COUNT).is_empty());
        assert_eq!(chunk_range(4, 4, 1), vec![(4, 1)]);
        assert_eq!(
            chunk_range(0, 129, MAX_BURST_COUNT),
            vec![(0, 64), (64, 64), (128, 2)]
        );
        assert_eq!(
            chunk_range(u32::MAX - 1, u32::MAX, MAX_BURST_COUNT),
            vec![(u32::MAX - 1, 2)]
        );
    }

    #[test]
    #[should_panic(expected = "max_len must be positive")]
    fn chunk_range_panics_on_zero_max_len() {
        let _ = chunk_range(0, 1, 0);
    }

    #[test]
    fn encodes_and_roundtrips_single_and_burst_register_ops() {
        assert_eq!(
            encode_write_request(0x0102_0304, 0x1122_3344),
            [0x80, 0x04, 0x03, 0x02, 0x01, 0x44, 0x33, 0x22, 0x11]
        );
        assert_eq!(
            encode_read_request(0x0102_0304),
            [0x00, 0x04, 0x03, 0x02, 0x01]
        );
        assert_eq!(
            encode_burst_read_request(10, 4),
            [0x43, 0x0A, 0x00, 0x00, 0x00]
        );

        let mut device = MockRegisterDevice::new([(0, 100), (1, -55), (2, 0x1234_5678)]);
        assert_eq!(read_register(&mut device, 1).unwrap(), -55);
        write_register(&mut device, 3, 999).unwrap();
        assert_eq!(
            read_registers(&mut device, 0, 3).unwrap(),
            vec![100, -55, 0x1234_5678, 999]
        );
    }

    #[test]
    fn read_register_flushes_stale_rx_and_reports_timeout_or_short_read() {
        let mut device = MockRegisterDevice::new([(0x10, 0xCAFE_BABE_u32 as i32)]);
        device.rx_queue = vec![0xDE, 0xAD, 0xBE, 0xEF];
        assert_eq!(
            read_register(&mut device, 0x10).unwrap(),
            0xCAFE_BABE_u32 as i32
        );
        assert_eq!(device.flush_count, 1);

        device.max_read_len = Some(0);
        let err = read_register(&mut device, 0x10).unwrap_err();
        assert!(matches!(err, InterfaceError::Timeout(ref m) if m.contains("timed out")));

        device.max_read_len = Some(2);
        let err = read_register(&mut device, 0x10).unwrap_err();
        assert!(matches!(err, InterfaceError::Timeout(ref m) if m.contains("Read 2 bytes")));
    }

    #[test]
    fn read_registers_handles_empty_multi_chunk_timeout_and_short_reads() {
        let regs: Vec<(u32, i32)> = (0..70).map(|i| (i, (i as i32) * 10)).collect();
        let mut device = MockRegisterDevice::new(regs);

        assert!(read_registers(&mut device, 10, 5).unwrap().is_empty());
        assert!(device.tx_log.is_empty());

        let values = read_registers(&mut device, 0, 69).unwrap();
        assert_eq!(values.len(), 70);
        assert_eq!(values[0], 0);
        assert_eq!(values[64], 640);
        assert_eq!(values[69], 690);
        assert_eq!(device.tx_log.len(), 2);

        device.max_read_len = Some(0);
        let err = read_registers(&mut device, 0, 1).unwrap_err();
        assert!(matches!(err, InterfaceError::Timeout(ref m) if m.contains("timed out")));

        device.max_read_len = Some(5);
        let err = read_registers(&mut device, 0, 1).unwrap_err();
        assert!(matches!(err, InterfaceError::Timeout(ref m) if m.contains("Read 5 bytes")));
    }

    #[test]
    fn write_all_handles_partial_writes_and_stalled_timeout() {
        let mut device = MockRegisterDevice::new([]);
        device.max_write_chunk = Some(3);
        write_all(&mut device, &[1, 2, 3, 4, 5, 6, 7]).unwrap();
        assert_eq!(device.tx_log, vec![vec![1, 2, 3], vec![4, 5, 6], vec![7]]);

        device.stall_writes = true;
        let err = write_all(&mut device, &[0xAA]).unwrap_err();
        assert!(matches!(err, InterfaceError::Timeout(ref m) if m.contains("write stalled")));
    }
}
