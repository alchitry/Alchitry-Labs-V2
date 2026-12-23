use std::path::Path;

use alchitry_boards::Board;

use crate::bitstream::{PreparedBitstream, prepare_bitstream};
use crate::board::BoardHardwareExt;
use crate::error::Result;
use crate::log::Log;
use crate::usb::ftdi::Ftdi;
use crate::usb::ftdi::lattice_spi::LatticeSpi;
use crate::usb::ftdi::xilinx_jtag::XilinxJtag;
use crate::usb::{UsbBackend, UsbUtil};

pub trait BoardLoader {
    fn erase_flash(&mut self) -> Result<()>;

    fn write_bin_file(&mut self, bin_file: &Path, flash: bool) -> Result<()> {
        let data = std::fs::read(bin_file)?;
        self.write_bin(&data, flash)
    }

    fn write_bin(&mut self, bin_data: &[u8], flash: bool) -> Result<()>;
}

pub fn create_loader(board: Board, ftdi: Box<dyn Ftdi>) -> Result<Box<dyn BoardLoader>> {
    if board.is_xilinx() {
        Ok(Box::new(XilinxJtag::init(ftdi, board)?))
    } else {
        Ok(Box::new(LatticeSpi::init(ftdi)?))
    }
}

fn log_prepared_header(prepared: &PreparedBitstream<'_>) {
    if let Some(summary) = prepared.header.as_ref().and_then(|h| h.summary()) {
        Log::println(format!("Parsed .bit header ({summary})"));
    }
}

fn with_loader<F>(board: Board, board_idx: usize, backend: Option<UsbBackend>, f: F) -> Result<bool>
where
    F: FnOnce(&mut dyn BoardLoader) -> Result<()>,
{
    let _guard = UsbUtil::lock().lock().unwrap_or_else(|e| e.into_inner());
    let ftdi = match backend {
        Some(b) => UsbUtil::open_ftdi_device_with_backend(Some(board), board_idx, b)?,
        None => UsbUtil::open_ftdi_device(Some(board), board_idx)?,
    };
    let Some(ftdi) = ftdi else {
        return Ok(false);
    };
    let mut loader = create_loader(board, ftdi)?;
    if let Err(err) = f(loader.as_mut()) {
        Log::error(err.to_string());
        return Err(err);
    }
    Ok(true)
}

pub fn erase(board: Board, board_idx: usize) -> Result<bool> {
    with_loader(board, board_idx, None, |loader| loader.erase_flash())
}

pub fn erase_with_backend(board: Board, board_idx: usize, backend: UsbBackend) -> Result<bool> {
    with_loader(board, board_idx, Some(backend), |loader| {
        loader.erase_flash()
    })
}

pub fn load_file(board: Board, board_idx: usize, bin_file: &Path, flash: bool) -> Result<bool> {
    let data = std::fs::read(bin_file)?;
    let prepared = prepare_bitstream(board, &data, Some(bin_file))?;
    with_loader(board, board_idx, None, |loader| {
        log_prepared_header(&prepared);
        loader.write_bin(prepared.payload, flash)
    })
}

pub fn load_file_with_backend(
    board: Board,
    board_idx: usize,
    bin_file: &Path,
    flash: bool,
    backend: UsbBackend,
) -> Result<bool> {
    let data = std::fs::read(bin_file)?;
    let prepared = prepare_bitstream(board, &data, Some(bin_file))?;
    with_loader(board, board_idx, Some(backend), |loader| {
        log_prepared_header(&prepared);
        loader.write_bin(prepared.payload, flash)
    })
}

pub fn load_bytes(board: Board, board_idx: usize, bin_data: &[u8], flash: bool) -> Result<bool> {
    let prepared = prepare_bitstream(board, bin_data, None)?;
    with_loader(board, board_idx, None, |loader| {
        log_prepared_header(&prepared);
        loader.write_bin(prepared.payload, flash)
    })
}

pub fn load_bytes_with_backend(
    board: Board,
    board_idx: usize,
    bin_data: &[u8],
    flash: bool,
    backend: UsbBackend,
) -> Result<bool> {
    let prepared = prepare_bitstream(board, bin_data, None)?;
    with_loader(board, board_idx, Some(backend), |loader| {
        log_prepared_header(&prepared);
        loader.write_bin(prepared.payload, flash)
    })
}
