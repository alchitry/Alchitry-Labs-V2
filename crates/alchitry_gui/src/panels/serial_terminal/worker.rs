use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use alchitry_boards::Board;
use alchitry_interface::UsbUtil;

#[derive(Debug)]
pub(super) enum SerialEvent {
    Data(Vec<u8>),
    Closed,
    Error(String),
}

pub(super) fn serial_worker(
    board: Board,
    index: usize,
    baud: u32,
    stop: Arc<AtomicBool>,
    writes: async_channel::Receiver<Vec<u8>>,
    events: async_channel::Sender<SerialEvent>,
) {
    let result = (|| -> Result<(), String> {
        let _lock = UsbUtil::lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut device = UsbUtil::open_serial(board, index)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| {
                format!(
                    "Could not open {} serial device {}",
                    board.name(),
                    index + 1
                )
            })?;
        device
            .set_baudrate(baud)
            .map_err(|error| error.to_string())?;
        let mut buffer = [0u8; 1024];
        while !stop.load(Ordering::Relaxed) {
            while let Ok(bytes) = writes.try_recv() {
                let mut offset = 0;
                while offset < bytes.len() {
                    if stop.load(Ordering::Relaxed) || events.is_closed() {
                        return Ok(());
                    }
                    let written = device
                        .write_data(&bytes[offset..])
                        .map_err(|error| error.to_string())?;
                    if written == 0 {
                        thread::sleep(Duration::from_millis(2));
                    } else {
                        offset += written;
                    }
                }
            }
            if stop.load(Ordering::Relaxed) || writes.is_closed() || events.is_closed() {
                break;
            }
            let count = device
                .read_data(&mut buffer)
                .map_err(|error| error.to_string())?;
            if count > 0 {
                if events
                    .send_blocking(SerialEvent::Data(buffer[..count].to_vec()))
                    .is_err()
                {
                    break;
                }
            } else {
                thread::sleep(Duration::from_millis(8));
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = events.send_blocking(SerialEvent::Error(error));
    }
    let _ = events.send_blocking(SerialEvent::Closed);
}
