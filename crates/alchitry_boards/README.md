# alchitry_boards

Static hardware catalog of supported Alchitry FPGA boards, pinout converters, bank voltages, and IO standards.

## Responsibilities

- **Board definitions & metadata:** Defines the `Board` enum (`Au`, `AuPlus`, `AuV2T35`, `AuV2T50`, `Cu`, `CuV2`, `PtV2T100`, `PtV2T200`), display ordering (`BOARD_DISPLAY_ORDER`), name/alias parsing (`Board::from_name`), FPGA part strings, FPGA family (`FpgaFamily::Artix7` / `FpgaFamily::Ice40`), default vendor toolchain (`Toolchain::Vivado` / `Toolchain::IceCube2`), iCE40 device/package identifiers, and SPI flash bus widths.
- **Pinout & converter tables:** Maps logical Alchitry board/element pin names to physical FPGA pins and IO banks via `PinConverter`, `Pin`, `BankVoltage`, `BoardSide`, and `ConverterVersion` (`V1`, `V2`, `PtAlpha`).
- **IO standard definitions:** Provides static `IoStandard` tables for Xilinx Artix-7 (`ARTIX7_IO_STANDARDS`) and Lattice iCE40 (`ICE40_IO_STANDARDS`), including VCCO requirements, supported directions (`PinDirection`), drive strengths, slew rates (`PinSlew`), differential termination, and VREF requirements.

## Key Modules

- `src/lib.rs` — `Board`, `FpgaFamily`, `Toolchain`, `PinConverter`, `IoStandard`, and lookup helpers.
- `src/pins/` — Checked-in static pinout tables for Au/Au+/Au V2 (`au.rs`), Cu/Cu V2 (`cu.rs`), and Pt V2 (`pt.rs`).
- `src/standards.rs` — Artix-7 and iCE40 IO standard tables.
- `SOURCE.md` — Provenance notes for the transcribed board and pinout data.

## Workspace Role

Zero-dependency leaf crate (`[dependencies]` is empty). Serves as the single source of truth for board hardware metadata across `alchitry_constraints`, `alchitry_library`, `alchitry_interface`, `alchitry_project`, `alchitry_build`, `alchitry_sim`, `alchitry_cli`, `alchitry_lsp`, and `alchitry_gui`.
