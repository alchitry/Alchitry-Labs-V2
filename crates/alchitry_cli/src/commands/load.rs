use std::{
    error::Error,
    ffi::OsString,
    io::{Error as IoError, ErrorKind},
    path::{Path, PathBuf},
    sync::Arc,
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_build::board_bin_path;
use alchitry_interface::{
    ALL_BOARDS, StdoutLogger, UsbBackend, UsbUtil, erase, erase_with_backend, load_file,
    load_file_with_backend, set_log_listener,
};
use alchitry_library::ComponentLibrary;
use alchitry_project::Workspace;

use crate::cli::{has_extension, load_project_workspace, next_arg_str, parse_board};

pub(crate) const LOAD_USAGE: &str = "usage: alchitry load <file.bin | project.alp> [--board <board>] [--index <n>] [--ram | --flash] [--backend d2xx|libusb]";
pub(crate) const ERASE_USAGE: &str =
    "usage: alchitry erase [--board <board>] [--index <n>] [--backend d2xx|libusb]";
pub(crate) const BOARDS_USAGE: &str = "usage: alchitry boards [--backend d2xx|libusb]";

fn load_usage_error() -> IoError {
    IoError::new(ErrorKind::InvalidInput, LOAD_USAGE)
}

fn erase_usage_error() -> IoError {
    IoError::new(ErrorKind::InvalidInput, ERASE_USAGE)
}

fn boards_usage_error() -> IoError {
    IoError::new(ErrorKind::InvalidInput, BOARDS_USAGE)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LoadArgs {
    pub(crate) target: PathBuf,
    pub(crate) board: Option<Board>,
    pub(crate) index: usize,
    pub(crate) flash: bool,
    pub(crate) backend: Option<UsbBackend>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EraseArgs {
    pub(crate) board: Option<Board>,
    pub(crate) index: usize,
    pub(crate) backend: Option<UsbBackend>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BoardsArgs {
    pub(crate) backend: Option<UsbBackend>,
}

fn parse_backend(value: &str) -> Result<UsbBackend, IoError> {
    match value.to_ascii_lowercase().as_str() {
        "d2xx" => Ok(UsbBackend::D2xx),
        "libusb" => Ok(UsbBackend::LibUsb),
        _ => Err(IoError::new(
            ErrorKind::InvalidInput,
            format!("unknown USB backend '{value}' (expected 'd2xx' or 'libusb')"),
        )),
    }
}

fn parse_index(value: &str) -> Result<usize, IoError> {
    value.parse::<usize>().map_err(|_| {
        IoError::new(
            ErrorKind::InvalidInput,
            format!("invalid --index value '{value}'"),
        )
    })
}

pub(crate) fn parse_load_args(args: &[OsString]) -> Result<LoadArgs, Box<dyn Error>> {
    let mut target = None;
    let mut board = None;
    let mut index = 0usize;
    let mut flash = true;
    let mut seen_mode = false;
    let mut backend = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].to_str() {
            Some("--board") => {
                let name = next_arg_str(args, &mut i, load_usage_error)?;
                board = Some(parse_board(name)?);
            }
            Some("--index") => {
                let raw = next_arg_str(args, &mut i, load_usage_error)?;
                index = parse_index(raw)?;
            }
            Some("--ram") => {
                if seen_mode && flash {
                    return Err(IoError::new(
                        ErrorKind::InvalidInput,
                        "cannot combine --ram and --flash",
                    )
                    .into());
                }
                flash = false;
                seen_mode = true;
            }
            Some("--flash") => {
                if seen_mode && !flash {
                    return Err(IoError::new(
                        ErrorKind::InvalidInput,
                        "cannot combine --ram and --flash",
                    )
                    .into());
                }
                flash = true;
                seen_mode = true;
            }
            Some("--backend") => {
                let raw = next_arg_str(args, &mut i, load_usage_error)?;
                backend = Some(parse_backend(raw)?);
            }
            Some(flag) if flag.starts_with("--") => return Err(load_usage_error().into()),
            _ => {
                if target.is_some() {
                    return Err(load_usage_error().into());
                }
                target = Some(PathBuf::from(&args[i]));
            }
        }
        i += 1;
    }

    let target = target.ok_or_else(load_usage_error)?;
    Ok(LoadArgs {
        target,
        board,
        index,
        flash,
        backend,
    })
}

pub(crate) fn parse_erase_args(args: &[OsString]) -> Result<EraseArgs, Box<dyn Error>> {
    let mut board = None;
    let mut index = 0usize;
    let mut backend = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].to_str() {
            Some("--board") => {
                let name = next_arg_str(args, &mut i, erase_usage_error)?;
                board = Some(parse_board(name)?);
            }
            Some("--index") => {
                let raw = next_arg_str(args, &mut i, erase_usage_error)?;
                index = parse_index(raw)?;
            }
            Some("--backend") => {
                let raw = next_arg_str(args, &mut i, erase_usage_error)?;
                backend = Some(parse_backend(raw)?);
            }
            _ => return Err(erase_usage_error().into()),
        }
        i += 1;
    }

    Ok(EraseArgs {
        board,
        index,
        backend,
    })
}

pub(crate) fn parse_boards_args(args: &[OsString]) -> Result<BoardsArgs, Box<dyn Error>> {
    let mut backend = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].to_str() {
            Some("--backend") => {
                let raw = next_arg_str(args, &mut i, boards_usage_error)?;
                backend = Some(parse_backend(raw)?);
            }
            _ => return Err(boards_usage_error().into()),
        }
        i += 1;
    }
    Ok(BoardsArgs { backend })
}

fn detect_boards(
    backend: Option<UsbBackend>,
) -> Result<std::collections::HashMap<Option<Board>, usize>, Box<dyn Error>> {
    let detected = match backend {
        Some(backend) => UsbUtil::try_detect_attached_boards_with_backend(backend),
        None => UsbUtil::try_detect_attached_boards(),
    }?;
    Ok(detected)
}

fn resolve_target_board(
    explicit: Option<Board>,
    backend: Option<UsbBackend>,
) -> Result<Board, Box<dyn Error>> {
    if let Some(board) = explicit {
        return Ok(board);
    }
    let detected = detect_boards(backend)?;
    let attached: Vec<Board> = ALL_BOARDS
        .into_iter()
        .filter(|board| detected.get(&Some(*board)).is_some_and(|&count| count > 0))
        .collect();
    match attached.as_slice() {
        [board] => Ok(*board),
        [] => Err(IoError::new(
            ErrorKind::NotFound,
            "no Alchitry boards detected; connect a board or specify --board",
        )
        .into()),
        _ => {
            let names = attached
                .iter()
                .map(|board| board.name())
                .collect::<Vec<_>>()
                .join(", ");
            Err(IoError::new(
                ErrorKind::InvalidInput,
                format!("multiple board types detected ({names}); specify --board"),
            )
            .into())
        }
    }
}

pub(crate) fn run_boards(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_boards_args(args)?;
    let detected = detect_boards(parsed.backend)?;
    let mut found = false;
    for board in ALL_BOARDS {
        if let Some(&count) = detected.get(&Some(board))
            && count > 0
        {
            found = true;
            println!("{} ({count})", board.name());
        }
    }
    if let Some(&unknown) = detected.get(&None)
        && unknown > 0
    {
        found = true;
        println!("Unknown FTDI board ({unknown})");
    }
    if !found {
        println!("No Alchitry boards detected.");
    }
    Ok(0)
}

pub(crate) fn run_load(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_load_args(args)?;
    let (board, bin_path) = if has_extension(&parsed.target, "alp") {
        let mut workspace = Workspace::new();
        let info = load_project_workspace(&mut workspace, &parsed.target, &ComponentLibrary::default())?;
        let board = parsed
            .board
            .or(info.board)
            .ok_or_else(|| {
                IoError::new(
                    ErrorKind::InvalidInput,
                    "project has no board selected; pass --board",
                )
            })?;
        let build_dir = info
            .path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("build");
        (board, board_bin_path(build_dir, board))
    } else {
        let board = resolve_target_board(parsed.board, parsed.backend)?;
        (board, parsed.target)
    };

    if !parsed.flash && board.family() == FpgaFamily::Ice40 {
        return Err(IoError::new(
            ErrorKind::InvalidInput,
            format!("loading {board} to RAM is not supported; use --flash instead"),
        )
        .into());
    }
    if !bin_path.is_file() {
        return Err(IoError::new(
            ErrorKind::NotFound,
            format!("bitstream not found at {}", bin_path.display()),
        )
        .into());
    }

    set_log_listener(Some(Arc::new(StdoutLogger)));
    let loaded = match parsed.backend {
        Some(backend) => load_file_with_backend(board, parsed.index, &bin_path, parsed.flash, backend)?,
        None => load_file(board, parsed.index, &bin_path, parsed.flash)?,
    };
    set_log_listener(None);
    if !loaded {
        eprintln!(
            "No {board} found at index {}.",
            parsed.index
        );
        return Ok(1);
    }
    Ok(0)
}

pub(crate) fn run_erase(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_erase_args(args)?;
    let board = resolve_target_board(parsed.board, parsed.backend)?;
    set_log_listener(Some(Arc::new(StdoutLogger)));
    let erased = match parsed.backend {
        Some(backend) => erase_with_backend(board, parsed.index, backend)?,
        None => erase(board, parsed.index)?,
    };
    set_log_listener(None);
    if !erased {
        eprintln!("No {board} found at index {}.", parsed.index);
        return Ok(1);
    }
    Ok(0)
}
