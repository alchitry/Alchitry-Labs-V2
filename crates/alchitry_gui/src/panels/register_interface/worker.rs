//! Background serial worker for Register Interface reads, writes, and live polling.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use alchitry_boards::Board;
use alchitry_interface::{
    SerialDevice, UsbUtil, group_contiguous_ranges, read_register, read_registers, write_register,
};

#[derive(Debug)]
pub(super) enum RegisterCommand {
    Read {
        address: u32,
    },
    Write {
        address: u32,
        value: i32,
    },
    UpdateWatch {
        addresses: Vec<u32>,
        collecting: bool,
    },
    ResetTime,
}

#[derive(Debug)]
pub(super) enum RegisterEvent {
    ReadComplete {
        address: u32,
        result: Result<i32, String>,
    },
    WriteComplete {
        address: u32,
        result: Result<(), String>,
    },
    BatchData {
        samples: Vec<(u32, i32)>,
        elapsed_s: f64,
    },
    Error(String),
    Closed,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn register_worker(
    board: Board,
    index: usize,
    baud: u32,
    initial_watched: Vec<u32>,
    initial_collecting: bool,
    stop: Arc<AtomicBool>,
    commands: async_channel::Receiver<RegisterCommand>,
    events: async_channel::Sender<RegisterEvent>,
) {
    let result = (|| -> Result<(), String> {
        let _lock = UsbUtil::lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let device = UsbUtil::open_serial(board, index)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| {
                format!(
                    "Could not open {} serial device {}",
                    board.name(),
                    index + 1
                )
            })?;
        run_worker_loop(
            device,
            baud,
            initial_watched,
            initial_collecting,
            stop,
            commands,
            &events,
        )
    })();
    if let Err(error) = result {
        let _ = events.send_blocking(RegisterEvent::Error(error));
    }
    let _ = events.send_blocking(RegisterEvent::Closed);
}

pub(super) fn run_worker_loop(
    mut device: Box<dyn SerialDevice>,
    baud: u32,
    mut watched_addresses: Vec<u32>,
    mut collecting: bool,
    stop: Arc<AtomicBool>,
    commands: async_channel::Receiver<RegisterCommand>,
    events: &async_channel::Sender<RegisterEvent>,
) -> Result<(), String> {
    device
        .set_baudrate(baud)
        .map_err(|error| error.to_string())?;
    device
        .set_timeouts(100, 100)
        .map_err(|error| error.to_string())?;
    device
        .flush_read_buffer()
        .map_err(|error| error.to_string())?;

    let mut time_origin = Instant::now();

    while !stop.load(Ordering::Relaxed) && !commands.is_closed() && !events.is_closed() {
        let had_activity = step_worker(
            device.as_mut(),
            &mut watched_addresses,
            &mut collecting,
            &mut time_origin,
            &stop,
            &commands,
            events,
        )?;
        if commands.is_closed() || events.is_closed() {
            break;
        }
        if !had_activity {
            thread::sleep(Duration::from_millis(20));
        } else if collecting && !watched_addresses.is_empty() && commands.is_empty() {
            thread::sleep(Duration::from_millis(16));
        }
    }

    Ok(())
}

/// Executes one polling + command-processing cycle on `device`.
/// Returns `Ok(true)` if any watch poll or manual request ran.
pub(super) fn step_worker(
    device: &mut dyn SerialDevice,
    watched_addresses: &mut Vec<u32>,
    collecting: &mut bool,
    time_origin: &mut Instant,
    stop: &AtomicBool,
    commands: &async_channel::Receiver<RegisterCommand>,
    events: &async_channel::Sender<RegisterEvent>,
) -> Result<bool, String> {
    let mut pending_ops = Vec::new();
    while let Ok(command) = commands.try_recv() {
        match command {
            RegisterCommand::UpdateWatch {
                addresses,
                collecting: new_collecting,
            } => {
                *watched_addresses = addresses;
                *collecting = new_collecting;
            }
            RegisterCommand::ResetTime => {
                *time_origin = Instant::now();
            }
            op @ (RegisterCommand::Read { .. } | RegisterCommand::Write { .. }) => {
                pending_ops.push(op);
            }
        }
    }

    if stop.load(Ordering::Relaxed) {
        return Ok(false);
    }

    let mut did_work = false;
    if *collecting && !watched_addresses.is_empty() {
        did_work = true;
        let ranges = group_contiguous_ranges(watched_addresses);
        let mut batch = Vec::with_capacity(watched_addresses.len());
        for (start, end) in ranges {
            if stop.load(Ordering::Relaxed) {
                return Ok(true);
            }
            let values = read_registers(device, start, end).map_err(|error| error.to_string())?;
            for (offset, value) in values.into_iter().enumerate() {
                batch.push((start + offset as u32, value));
            }
        }
        if !batch.is_empty()
            && events
                .send_blocking(RegisterEvent::BatchData {
                    samples: batch,
                    elapsed_s: time_origin.elapsed().as_secs_f64(),
                })
                .is_err()
        {
            return Ok(true);
        }
    }

    for op in pending_ops {
        if stop.load(Ordering::Relaxed) {
            return Ok(true);
        }
        did_work = true;
        match op {
            RegisterCommand::Read { address } => {
                let result = read_register(device, address).map_err(|error| error.to_string());
                if events
                    .send_blocking(RegisterEvent::ReadComplete { address, result })
                    .is_err()
                {
                    return Ok(true);
                }
            }
            RegisterCommand::Write { address, value } => {
                let result =
                    write_register(device, address, value).map_err(|error| error.to_string());
                if events
                    .send_blocking(RegisterEvent::WriteComplete { address, result })
                    .is_err()
                {
                    return Ok(true);
                }
            }
            RegisterCommand::UpdateWatch { .. } | RegisterCommand::ResetTime => {}
        }
    }

    Ok(did_work)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, VecDeque},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };

    use alchitry_interface::{InterfaceError, Result as InterfaceResult, SerialDevice};

    use super::{RegisterCommand, RegisterEvent, run_worker_loop, step_worker};

    #[derive(Default)]
    struct MockSerialDevice {
        registers: HashMap<u32, i32>,
        rx_queue: VecDeque<u8>,
        write_log: Vec<Vec<u8>>,
        baud_set: Option<u32>,
        fail_set_baud: bool,
        fail_write: bool,
        fail_read_timeout: bool,
        burst_requests: Vec<(u32, usize)>,
        single_reads: Vec<u32>,
    }

    impl MockSerialDevice {
        fn with_registers(entries: impl IntoIterator<Item = (u32, i32)>) -> Self {
            Self {
                registers: entries.into_iter().collect(),
                ..Self::default()
            }
        }
    }

    impl SerialDevice for MockSerialDevice {
        fn set_baudrate(&mut self, baud: u32) -> InterfaceResult<u32> {
            if self.fail_set_baud {
                return Err(InterfaceError::Timeout("baud setup failed".to_owned()));
            }
            self.baud_set = Some(baud);
            Ok(baud)
        }

        fn set_dtr_rts(&mut self, _: bool, _: bool) -> InterfaceResult<()> {
            Ok(())
        }

        fn set_timeouts(&mut self, _: u32, _: u32) -> InterfaceResult<()> {
            Ok(())
        }

        fn write_data(&mut self, data: &[u8]) -> InterfaceResult<usize> {
            if self.fail_write {
                return Err(InterfaceError::Timeout("write failed".to_owned()));
            }
            self.write_log.push(data.to_vec());
            let cmd = data[0];
            if (cmd & (1 << 7)) != 0 && data.len() >= 9 {
                let addr = u32::from_le_bytes(data[1..5].try_into().unwrap());
                let val = i32::from_le_bytes(data[5..9].try_into().unwrap());
                self.registers.insert(addr, val);
            } else if (cmd & (1 << 6)) != 0 && data.len() >= 5 {
                let count = ((cmd & 0x3f) as usize) + 1;
                let start = u32::from_le_bytes(data[1..5].try_into().unwrap());
                self.burst_requests.push((start, count));
                if !self.fail_read_timeout {
                    for offset in 0..count {
                        let val = self
                            .registers
                            .get(&(start + offset as u32))
                            .copied()
                            .unwrap_or(0);
                        self.rx_queue.extend(val.to_le_bytes());
                    }
                }
            } else if data.len() >= 5 {
                let addr = u32::from_le_bytes(data[1..5].try_into().unwrap());
                self.single_reads.push(addr);
                if !self.fail_read_timeout {
                    let val = self.registers.get(&addr).copied().unwrap_or(0);
                    self.rx_queue.extend(val.to_le_bytes());
                }
            }
            Ok(data.len())
        }

        fn read_data_with_timeout(&mut self, data: &mut [u8]) -> InterfaceResult<usize> {
            if self.fail_read_timeout {
                return Ok(0);
            }
            let n = data.len().min(self.rx_queue.len());
            for slot in &mut data[..n] {
                *slot = self.rx_queue.pop_front().unwrap();
            }
            Ok(n)
        }

        fn read_data(&mut self, data: &mut [u8]) -> InterfaceResult<usize> {
            self.read_data_with_timeout(data)
        }

        fn flush_read_buffer(&mut self) -> InterfaceResult<()> {
            self.rx_queue.clear();
            Ok(())
        }
    }

    #[test]
    fn step_worker_batches_contiguous_and_splits_non_contiguous_watch_addresses() {
        let mut device = MockSerialDevice::with_registers([(0, 10), (1, 20), (2, 30), (10, 99)]);
        let mut watched = vec![10, 1, 0, 2];
        let mut collecting = true;
        let mut origin = Instant::now();
        let stop = AtomicBool::new(false);
        let (_cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();

        let active = step_worker(
            &mut device,
            &mut watched,
            &mut collecting,
            &mut origin,
            &stop,
            &cmd_rx,
            &evt_tx,
        )
        .unwrap();
        assert!(active);
        assert_eq!(device.burst_requests, vec![(0, 3), (10, 1)]);

        match evt_rx.try_recv().unwrap() {
            RegisterEvent::BatchData { samples, .. } => {
                assert_eq!(samples, vec![(0, 10), (1, 20), (2, 30), (10, 99)]);
            }
            other => panic!("expected BatchData, got {other:?}"),
        }
    }

    #[test]
    fn step_worker_handles_update_watch_and_reset_time() {
        let mut device = MockSerialDevice::with_registers([(5, 42)]);
        let mut watched = Vec::new();
        let mut collecting = false;
        let mut origin = Instant::now() - Duration::from_secs(60);
        let stop = AtomicBool::new(false);
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();

        cmd_tx
            .send_blocking(RegisterCommand::UpdateWatch {
                addresses: vec![5],
                collecting: true,
            })
            .unwrap();
        cmd_tx.send_blocking(RegisterCommand::ResetTime).unwrap();

        let active = step_worker(
            &mut device,
            &mut watched,
            &mut collecting,
            &mut origin,
            &stop,
            &cmd_rx,
            &evt_tx,
        )
        .unwrap();
        assert!(active);
        assert_eq!(watched, vec![5]);
        assert!(collecting);
        match evt_rx.try_recv().unwrap() {
            RegisterEvent::BatchData { samples, elapsed_s } => {
                assert_eq!(samples, vec![(5, 42)]);
                assert!(
                    elapsed_s < 5.0,
                    "ResetTime should reset elapsed_s, got {elapsed_s}"
                );
            }
            other => panic!("expected BatchData, got {other:?}"),
        }
    }

    #[test]
    fn step_worker_reports_manual_read_write_errors_without_failing_worker() {
        let mut device = MockSerialDevice {
            fail_read_timeout: true,
            fail_write: true,
            ..MockSerialDevice::default()
        };
        let mut watched = Vec::new();
        let mut collecting = false;
        let mut origin = Instant::now();
        let stop = AtomicBool::new(false);
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();

        cmd_tx
            .send_blocking(RegisterCommand::Read { address: 0x10 })
            .unwrap();
        cmd_tx
            .send_blocking(RegisterCommand::Write {
                address: 0x20,
                value: 7,
            })
            .unwrap();

        let active = step_worker(
            &mut device,
            &mut watched,
            &mut collecting,
            &mut origin,
            &stop,
            &cmd_rx,
            &evt_tx,
        )
        .unwrap();
        assert!(active);

        match evt_rx.try_recv().unwrap() {
            RegisterEvent::ReadComplete { address, result } => {
                assert_eq!(address, 0x10);
                assert!(result.is_err());
            }
            other => panic!("expected ReadComplete, got {other:?}"),
        }
        match evt_rx.try_recv().unwrap() {
            RegisterEvent::WriteComplete { address, result } => {
                assert_eq!(address, 0x20);
                assert!(result.is_err());
            }
            other => panic!("expected WriteComplete, got {other:?}"),
        }
    }

    #[test]
    fn step_worker_propagates_fatal_batch_read_error() {
        let mut device = MockSerialDevice {
            fail_read_timeout: true,
            ..MockSerialDevice::default()
        };
        let mut watched = vec![0];
        let mut collecting = true;
        let mut origin = Instant::now();
        let stop = AtomicBool::new(false);
        let (_cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, _evt_rx) = async_channel::unbounded();

        let err = step_worker(
            &mut device,
            &mut watched,
            &mut collecting,
            &mut origin,
            &stop,
            &cmd_rx,
            &evt_tx,
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "{err}");
    }

    #[test]
    fn step_worker_respects_stop_flag_before_doing_work() {
        let mut device = MockSerialDevice::with_registers([(0, 1)]);
        let mut watched = vec![0];
        let mut collecting = true;
        let mut origin = Instant::now();
        let stop = AtomicBool::new(true);
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();
        cmd_tx
            .send_blocking(RegisterCommand::Read { address: 0 })
            .unwrap();

        let active = step_worker(
            &mut device,
            &mut watched,
            &mut collecting,
            &mut origin,
            &stop,
            &cmd_rx,
            &evt_tx,
        )
        .unwrap();
        assert!(!active);
        assert!(device.burst_requests.is_empty());
        assert!(device.single_reads.is_empty());
        assert!(evt_rx.is_empty());
    }

    #[test]
    fn run_worker_loop_propagates_setup_failure_and_exits_when_stopped() {
        let failing = MockSerialDevice {
            fail_set_baud: true,
            ..MockSerialDevice::default()
        };
        let (_cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, _evt_rx) = async_channel::unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let err = run_worker_loop(
            Box::new(failing),
            1_000_000,
            Vec::new(),
            false,
            stop,
            cmd_rx.clone(),
            &evt_tx,
        )
        .unwrap_err();
        assert!(err.contains("baud setup failed"), "{err}");

        let ok_device = MockSerialDevice::default();
        let stopped = Arc::new(AtomicBool::new(true));
        assert!(stopped.load(Ordering::Relaxed));
        run_worker_loop(
            Box::new(ok_device),
            1_000_000,
            Vec::new(),
            false,
            stopped,
            cmd_rx,
            &evt_tx,
        )
        .unwrap();
    }
}
