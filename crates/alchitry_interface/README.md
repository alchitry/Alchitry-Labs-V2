# alchitry_interface

Hardware communication, FPGA programming, and UART Register Interface protocol library for Alchitry boards over USB (FTDI D2XX, FTDI D3XX, libusb, and serial).

## Responsibilities

- **Board programming & flash management:** Implements `BoardLoader` and high-level helpers (`load_file`, `load_bytes`, `erase`, and `*_with_backend` variants) to configure FPGA volatile RAM or program/erase onboard SPI flash across Xilinx Artix-7 (`XilinxJtag`, supporting both `.bit` with part validation and raw `.bin`) and Lattice iCE40 (`LatticeSpi`, raw `.bin`) boards.
- **FTDI & USB transport backends:** Abstracts FTDI communication behind the `Ftdi` trait with runtime-selectable backends (`FtdiD2xx` via dynamically loaded D2XX libraries and `FtdiLibUsb` via `rusb`), plus `UsbUtil` for device discovery, locking, and backend selection.
- **Low-level FPGA protocols:** Implements FTDI MPSSE (`Mpsse`), IEEE 1149.1 JTAG state machine and shifting (`Jtag`, `JtagState`), Xilinx JTAG configuration (`XilinxJtag`), Lattice SPI flash programming (`LatticeSpi`), and FTDI EEPROM generation (`eeprom`).
- **UART Register Interface protocol (`register_interface`):** Implements wire framing, contiguous-range batching, and single/burst read & write operations (`write_register`, `read_register`, `read_registers`, `group_contiguous_ranges`, `chunk_range`, `encode_*`) for Alchitry's `reg_interface.luc` UART protocol.
- **Alchitry Ft / Ft+ high-speed USB:** Supports FT600/FT601 SuperSpeed USB communication (`AlchitryFt`, `FtType`) through dynamically loaded FTDI D3XX bindings (`D3xx`, `D3xxConnection`).
- **Serial communication:** Provides serial port discovery and I/O (`SerialDevice`, `GenericSerial`) used for UART terminals and register-interface communication.
- **Hardware board descriptors & logging:** Extends `alchitry_boards::Board` with USB descriptors, JTAG ID codes, and flash bridge binaries (`BoardHardwareExt`, `UsbDescriptor`), reusing `alchitry_boards::BOARD_DISPLAY_ORDER` (`ALL_BOARDS`) and `Board::family()`, and exposes pluggable progress/log reporting (`Log`, `LogListener`, `LoadStage`).

## Key Modules

- `src/bitstream.rs` — Xilinx `.bit` TLV header parser, part compatibility checks, and `.bit`/`.bin` bitstream preparation helpers.
- `src/board.rs` — `BoardHardwareExt`, USB descriptors, JTAG IDs, and embedded flash bridge bitstreams.
- `src/register_interface.rs` — UART Register Interface wire protocol and serial read/write client helpers.
- `src/alchitry_ft.rs` — High-level `AlchitryFt` interface for FT600/FT601 boards.
- `src/usb/` — USB backend selection (`mod.rs`), `BoardLoader` (`board_loader.rs`), serial ports (`serial.rs`), USB device enumeration (`usb_device.rs`), and FTDI drivers/protocols (`ftdi/`).
- `src/log.rs`, `src/error.rs` — Progress/logging hooks and `InterfaceError` types.

## Workspace Role

Depends on `alchitry_boards` (plus native USB/serial crates `rusb`, `serialport`, `libloading`). Used by `alchitry_cli` (board detection/loading/erasing) and `alchitry_gui` (programming, serial terminal, and register interface).
