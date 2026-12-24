use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_build::board_bin_path;
use alchitry_interface::{
    ALL_BOARDS, NoopLogger, UsbBackend, UsbUtil, load_file, load_file_with_backend, read_register,
    read_registers, set_log_listener, write_register,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    protocol::ToolOutcome,
    state::{ServerState, has_extension, parse_board_arg},
};

const DEFAULT_REGISTER_BAUD: u32 = 1_000_000;

fn parse_backend(value: &str) -> Result<UsbBackend, String> {
    match value.to_ascii_lowercase().as_str() {
        "d2xx" => Ok(UsbBackend::D2xx),
        "libusb" => Ok(UsbBackend::LibUsb),
        other => Err(format!(
            "unknown USB backend '{other}'; expected 'd2xx' or 'libusb'"
        )),
    }
}

fn require_hardware_enabled(state: &ServerState) -> Result<(), ToolOutcome> {
    if state.config.allow_hardware {
        Ok(())
    } else {
        Err(ToolOutcome::error(
            "hardware access is disabled; restart the MCP server with `alchitry mcp --allow-hardware` to enable board loading and register access",
        ))
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HardwareBoardsArgs {
    backend: Option<String>,
}

pub fn hardware_boards(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: HardwareBoardsArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let backend = match args.backend.as_deref() {
        Some(raw) => match parse_backend(raw) {
            Ok(b) => Some(b),
            Err(error) => return ToolOutcome::error(error),
        },
        None => None,
    };
    let detected = match backend {
        Some(b) => UsbUtil::try_detect_attached_boards_with_backend(b),
        None => UsbUtil::try_detect_attached_boards(),
    };
    let detected = match detected {
        Ok(map) => map,
        Err(error) => {
            return ToolOutcome::error(format!("failed to enumerate USB boards: {error}"));
        }
    };

    let mut boards = Vec::new();
    for board in ALL_BOARDS {
        if let Some(&count) = detected.get(&Some(board))
            && count > 0
        {
            boards.push(json!({
                "board": board.name(),
                "count": count,
                "family": format!("{:?}", board.family()),
            }));
        }
    }
    let unknown_count = detected.get(&None).copied().unwrap_or(0);
    ToolOutcome::ok(json!({
        "hardwareMutationsEnabled": state.config.allow_hardware,
        "boards": boards,
        "unknownFtdiCount": unknown_count,
    }))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HardwareLoadArgs {
    project: Option<String>,
    bitstream: Option<String>,
    board: Option<String>,
    index: Option<usize>,
    #[serde(default)]
    flash: bool,
    backend: Option<String>,
}

pub fn hardware_load(state: &mut ServerState, args: Value) -> ToolOutcome {
    if let Err(outcome) = require_hardware_enabled(state) {
        return outcome;
    }
    let args: HardwareLoadArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let backend = match args.backend.as_deref() {
        Some(raw) => match parse_backend(raw) {
            Ok(b) => Some(b),
            Err(error) => return ToolOutcome::error(error),
        },
        None => None,
    };
    let explicit_board = match args.board.as_deref() {
        Some(raw) => match parse_board_arg(raw) {
            Ok(b) => Some(b),
            Err(error) => return ToolOutcome::error(error),
        },
        None => None,
    };

    let (board, bin_path) = if let Some(bitstream) = args.bitstream.as_deref() {
        let bin = PathBuf::from(bitstream);
        if has_extension(&bin, "alp") {
            return ToolOutcome::error(
                "pass .alp paths via `project`, or a .bin file via `bitstream`",
            );
        }
        let board = match resolve_board_for_hardware(state, explicit_board, backend) {
            Ok(board) => board,
            Err(error) => return ToolOutcome::error(error),
        };
        (board, bin)
    } else {
        let project_path = match state.resolve_project_path(args.project.as_deref()) {
            Ok(path) => path,
            Err(error) => return ToolOutcome::error(error),
        };
        let info = match state.load_project(&project_path, &[]) {
            Ok(info) => info,
            Err(error) => return ToolOutcome::error(error),
        };
        let Some(board) = explicit_board.or(info.board) else {
            return ToolOutcome::error("project has no board selected; pass `board`");
        };
        let build_dir = info
            .path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("build");
        (board, board_bin_path(build_dir, board))
    };

    if !args.flash && board.family() == FpgaFamily::Ice40 {
        return ToolOutcome::error(format!(
            "loading {} to RAM is not supported on iCE40 boards; set `flash: true`",
            board.name()
        ));
    }
    if !bin_path.is_file() {
        return ToolOutcome::error(format!("bitstream not found at {}", bin_path.display()));
    }

    // Keep stdout clean for MCP JSON-RPC framing.
    set_log_listener(Some(Arc::new(NoopLogger)));
    let index = args.index.unwrap_or(0);
    let result = match backend {
        Some(b) => load_file_with_backend(board, index, &bin_path, args.flash, b),
        None => load_file(board, index, &bin_path, args.flash),
    };
    match result {
        Ok(true) => ToolOutcome::ok(json!({
            "loaded": true,
            "board": board.name(),
            "index": index,
            "target": if args.flash { "flash" } else { "ram" },
            "bitstream": bin_path.display().to_string(),
        })),
        Ok(false) => ToolOutcome::error(format!(
            "failed to load {} onto {} (board not found or programming failed)",
            bin_path.display(),
            board.name()
        )),
        Err(error) => ToolOutcome::error(format!("hardware load error: {error}")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterReadArgs {
    address: u32,
    count: Option<u32>,
    board: Option<String>,
    index: Option<usize>,
    baud: Option<u32>,
    backend: Option<String>,
}

pub fn register_read(state: &mut ServerState, args: Value) -> ToolOutcome {
    if let Err(outcome) = require_hardware_enabled(state) {
        return outcome;
    }
    let args: RegisterReadArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let count = args.count.unwrap_or(1).clamp(1, 256);
    let backend = match args.backend.as_deref() {
        Some(raw) => match parse_backend(raw) {
            Ok(b) => Some(b),
            Err(error) => return ToolOutcome::error(error),
        },
        None => None,
    };
    let explicit_board = match args.board.as_deref() {
        Some(raw) => match parse_board_arg(raw) {
            Ok(b) => Some(b),
            Err(error) => return ToolOutcome::error(error),
        },
        None => None,
    };
    let board = match resolve_board_for_hardware(state, explicit_board, backend) {
        Ok(board) => board,
        Err(error) => return ToolOutcome::error(error),
    };

    set_log_listener(Some(Arc::new(NoopLogger)));
    let index = args.index.unwrap_or(0);
    let mut serial = match open_register_serial(board, index, args.baud, backend) {
        Ok(serial) => serial,
        Err(error) => return ToolOutcome::error(error),
    };

    let values = if count == 1 {
        match read_register(serial.as_mut(), args.address) {
            Ok(val) => vec![val],
            Err(error) => return ToolOutcome::error(format!("register read failed: {error}")),
        }
    } else {
        let Some(end) = args.address.checked_add(count - 1) else {
            return ToolOutcome::error("address + count overflows u32");
        };
        match read_registers(serial.as_mut(), args.address, end) {
            Ok(vals) => vals,
            Err(error) => {
                return ToolOutcome::error(format!("register burst read failed: {error}"));
            }
        }
    };

    let entries: Vec<Value> = values
        .into_iter()
        .enumerate()
        .map(|(offset, value)| {
            let addr = args.address + offset as u32;
            json!({
                "address": addr,
                "addressHex": format!("0x{addr:08X}"),
                "value": value,
                "unsigned": value as u32,
                "hex": format!("0x{:08X}", value as u32),
            })
        })
        .collect();

    ToolOutcome::ok(json!({
        "board": board.name(),
        "index": index,
        "registers": entries,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterWriteArgs {
    address: u32,
    value: i64,
    board: Option<String>,
    index: Option<usize>,
    baud: Option<u32>,
    backend: Option<String>,
}

pub fn register_write(state: &mut ServerState, args: Value) -> ToolOutcome {
    if let Err(outcome) = require_hardware_enabled(state) {
        return outcome;
    }
    let args: RegisterWriteArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    // Accept both signed 32-bit and unsigned 32-bit integer encodings.
    let data: i32 = if let Ok(signed) = i32::try_from(args.value) {
        signed
    } else if let Ok(unsigned) = u32::try_from(args.value) {
        unsigned as i32
    } else {
        return ToolOutcome::error(format!(
            "register value {} is outside 32-bit range",
            args.value
        ));
    };

    let backend = match args.backend.as_deref() {
        Some(raw) => match parse_backend(raw) {
            Ok(b) => Some(b),
            Err(error) => return ToolOutcome::error(error),
        },
        None => None,
    };
    let explicit_board = match args.board.as_deref() {
        Some(raw) => match parse_board_arg(raw) {
            Ok(b) => Some(b),
            Err(error) => return ToolOutcome::error(error),
        },
        None => None,
    };
    let board = match resolve_board_for_hardware(state, explicit_board, backend) {
        Ok(board) => board,
        Err(error) => return ToolOutcome::error(error),
    };

    set_log_listener(Some(Arc::new(NoopLogger)));
    let index = args.index.unwrap_or(0);
    let mut serial = match open_register_serial(board, index, args.baud, backend) {
        Ok(serial) => serial,
        Err(error) => return ToolOutcome::error(error),
    };

    if let Err(error) = write_register(serial.as_mut(), args.address, data) {
        return ToolOutcome::error(format!("register write failed: {error}"));
    }

    ToolOutcome::ok(json!({
        "written": true,
        "board": board.name(),
        "index": index,
        "address": args.address,
        "addressHex": format!("0x{:08X}", args.address),
        "value": data,
        "hex": format!("0x{:08X}", data as u32),
    }))
}

fn open_register_serial(
    board: Board,
    index: usize,
    baud: Option<u32>,
    backend: Option<UsbBackend>,
) -> Result<Box<dyn alchitry_interface::SerialDevice>, String> {
    let opened = match backend {
        Some(b) => UsbUtil::open_serial_with_backend(board, index, b),
        None => UsbUtil::open_serial(board, index),
    }
    .map_err(|error| {
        format!(
            "failed to open serial interface for {}: {error}",
            board.name()
        )
    })?;
    let mut serial = opened.ok_or_else(|| {
        format!(
            "no serial interface found for {} (index {index})",
            board.name()
        )
    })?;
    let target_baud = baud.unwrap_or(DEFAULT_REGISTER_BAUD);
    serial
        .set_baudrate(target_baud)
        .map_err(|error| format!("failed to configure baud rate {target_baud}: {error}"))?;
    let _ = serial.set_timeouts(500, 500);
    Ok(serial)
}

fn resolve_board_for_hardware(
    state: &ServerState,
    explicit: Option<Board>,
    backend: Option<UsbBackend>,
) -> Result<Board, String> {
    if let Some(board) = explicit {
        return Ok(board);
    }
    if let Some(board) = state.workspace().board() {
        return Ok(board);
    }
    let detected = match backend {
        Some(b) => UsbUtil::try_detect_attached_boards_with_backend(b),
        None => UsbUtil::try_detect_attached_boards(),
    }
    .map_err(|error| format!("failed to detect USB boards: {error}"))?;
    let attached: Vec<Board> = ALL_BOARDS
        .into_iter()
        .filter(|board| detected.get(&Some(*board)).is_some_and(|&count| count > 0))
        .collect();
    match attached.as_slice() {
        [only] => Ok(*only),
        [] => Err("no Alchitry boards detected; connect a board or pass `board`".to_owned()),
        many => {
            let names = many.iter().map(|b| b.name()).collect::<Vec<_>>().join(", ");
            Err(format!(
                "multiple board types detected ({names}); specify `board` explicitly"
            ))
        }
    }
}
