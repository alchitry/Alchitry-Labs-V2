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

    while !stop.load(Ordering::Relaxed) {
        let had_activity = step_worker(
            device.as_mut(),
            &mut watched_addresses,
            &mut collecting,
            &mut time_origin,
            &stop,
            &commands,
            events,
        )?;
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
