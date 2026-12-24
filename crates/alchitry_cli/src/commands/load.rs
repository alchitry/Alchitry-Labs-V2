use std::{
    error::Error,
    ffi::OsString,
    io::{Error as IoError, ErrorKind},
    path::{Path, PathBuf},
    sync::Arc,
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_build::board_bitstream_path;
use alchitry_interface::{
    ALL_BOARDS, StdoutLogger, UsbBackend, UsbUtil, erase, erase_with_backend, load_file,
    load_file_with_backend, set_log_listener,
};
use alchitry_library::ComponentLibrary;
use alchitry_project::Workspace;

use crate::cli::{has_extension, load_project_workspace, next_arg_str, parse_board};

pub(crate) const LOAD_USAGE: &str = "usage: alchitry load <file.bit | file.bin | project.alp> [--board <board>] [--index <n>] [--ram | --flash] [--backend d2xx|libusb]";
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

fn resolve_detected_board(
    explicit: Option<Board>,
    detected: &std::collections::HashMap<Option<Board>, usize>,
) -> Result<Board, IoError> {
    if let Some(board) = explicit {
        return Ok(board);
    }
    let attached: Vec<Board> = ALL_BOARDS
        .into_iter()
        .filter(|board| detected.get(&Some(*board)).is_some_and(|&count| count > 0))
        .collect();
    match attached.as_slice() {
        [board] => Ok(*board),
        [] => Err(IoError::new(
            ErrorKind::NotFound,
            "no Alchitry boards detected; connect a board or specify --board",
        )),
        _ => {
            let names = attached
                .iter()
                .map(|board| board.name())
                .collect::<Vec<_>>()
                .join(", ");
            Err(IoError::new(
                ErrorKind::InvalidInput,
                format!("multiple board types detected ({names}); specify --board"),
            ))
        }
    }
}

fn resolve_target_board(
    explicit: Option<Board>,
    backend: Option<UsbBackend>,
) -> Result<Board, Box<dyn Error>> {
    if let Some(board) = explicit {
        return Ok(board);
    }
    let detected = detect_boards(backend)?;
    Ok(resolve_detected_board(None, &detected)?)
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
    let (board, bitstream_path) = if has_extension(&parsed.target, "alp") {
        let mut workspace = Workspace::new();
        let info =
            load_project_workspace(&mut workspace, &parsed.target, &ComponentLibrary::default())?;
        let board = parsed.board.or(info.board).ok_or_else(|| {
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
        (board, board_bitstream_path(build_dir, board))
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
    if has_extension(&bitstream_path, "bit") && board.family() == FpgaFamily::Ice40 {
        return Err(IoError::new(
            ErrorKind::InvalidInput,
            format!(
                "loading .bit files to {board} is not supported; provide a raw .bin file instead"
            ),
        )
        .into());
    }
    if !bitstream_path.is_file() {
        return Err(IoError::new(
            ErrorKind::NotFound,
            format!("bitstream not found at {}", bitstream_path.display()),
        )
        .into());
    }

    set_log_listener(Some(Arc::new(StdoutLogger)));
    let loaded = match parsed.backend {
        Some(backend) => {
            load_file_with_backend(board, parsed.index, &bitstream_path, parsed.flash, backend)?
        }
        None => load_file(board, parsed.index, &bitstream_path, parsed.flash)?,
    };
    set_log_listener(None);
    if !loaded {
        eprintln!("No {board} found at index {}.", parsed.index);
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

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, ffi::OsString, fs, path::PathBuf};

    use alchitry_boards::Board;
    use alchitry_interface::UsbBackend;

    use super::{
        LOAD_USAGE, parse_backend, parse_erase_args, parse_load_args, resolve_detected_board,
        run_load,
    };

    fn os_args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn load_parser_accepts_bit_and_bin_and_rejects_invalid_combinations() {
        assert!(LOAD_USAGE.contains("file.bit"));
        assert!(LOAD_USAGE.contains("file.bin"));

        let parsed_bit = parse_load_args(&os_args(&["alchitry_au.bit", "--ram"])).unwrap();
        assert_eq!(parsed_bit.target, PathBuf::from("alchitry_au.bit"));
        assert!(!parsed_bit.flash);

        assert!(parse_load_args(&os_args(&["a.bin", "--flash", "--ram"])).is_err());
        assert!(parse_load_args(&os_args(&["a.bin", "--ram", "--flash"])).is_err());
        assert!(parse_load_args(&os_args(&["a.bin", "b.bin"])).is_err());
        assert!(parse_load_args(&os_args(&["a.bin", "--index", "abc"])).is_err());
        assert!(parse_load_args(&os_args(&["a.bin", "--index", "-1"])).is_err());
        assert!(parse_load_args(&os_args(&["a.bin", "--backend", "ftdi"])).is_err());
        assert!(parse_erase_args(&os_args(&["--index", "bad"])).is_err());

        // Case-insensitive backend parsing.
        assert_eq!(parse_backend("D2XX").unwrap(), UsbBackend::D2xx);
        assert_eq!(parse_backend("LibUsb").unwrap(), UsbBackend::LibUsb);
        assert!(parse_backend("invalid").is_err());
    }

    #[test]
    fn run_load_rejects_bit_on_ice40_and_invalid_bit_before_usb() {
        let bit_path =
            std::env::temp_dir().join(format!("alchitry-cli-load-test-{}.bit", std::process::id()));
        fs::write(&bit_path, b"not a valid bit file").unwrap();

        let bit_str = bit_path.to_str().unwrap();
        let cu_err = run_load(&os_args(&[bit_str, "--board", "Cu"])).unwrap_err();
        assert!(
            cu_err.to_string().contains("not supported"),
            "unexpected error: {cu_err}"
        );

        let au_err = run_load(&os_args(&[bit_str, "--board", "Au"])).unwrap_err();
        assert!(
            au_err.to_string().contains("Invalid bitstream"),
            "unexpected error: {au_err}"
        );

        let _ = fs::remove_file(&bit_path);
    }

    #[test]
    fn resolve_detected_board_handles_explicit_empty_single_and_ambiguous_sets() {
        let empty = HashMap::new();
        assert_eq!(
            resolve_detected_board(Some(Board::Au), &empty).unwrap(),
            Board::Au
        );
        let none_err = resolve_detected_board(None, &empty).unwrap_err();
        assert!(none_err.to_string().contains("no Alchitry boards detected"));

        let mut single = HashMap::new();
        single.insert(Some(Board::CuV2), 2);
        single.insert(None, 1);
        assert_eq!(resolve_detected_board(None, &single).unwrap(), Board::CuV2);

        let mut multi = HashMap::new();
        multi.insert(Some(Board::Au), 1);
        multi.insert(Some(Board::Cu), 1);
        let multi_err = resolve_detected_board(None, &multi).unwrap_err();
        assert!(
            multi_err
                .to_string()
                .contains("multiple board types detected")
        );
    }
}
