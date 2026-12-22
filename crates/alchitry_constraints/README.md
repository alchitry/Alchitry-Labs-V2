# alchitry_constraints

Semantic constraint checker, constraint data model, configurable Vivado bitstream settings, and toolchain constraint exporter for Alchitry Constraint Files (`.acf`) and native constraint formats.

## Responsibilities

- **Constraint data model:** Defines board-independent constraint structures (`ConstraintFile`, `ConstraintSet`, `PinConstraint`, `PinAttributes`, `PinPull`, `NativeBlock`, `PortPath`, `Selector`, `TopPorts`) and native format classification (`ConstraintFormat`: XDC, PCF, SDC).
- **ACF semantic validation:** Validates parsed `.acf` files against a target `Board` and top-level port list (`check_acf`), checking pin existence, pin/bank conflicts, pin directions, IO standard compatibility, VCCO/bank voltage rules, pull resistors, drive strength, slew rate, clocks, and attribute constraints.
- **Port coverage checking:** Verifies that top-level ports are properly constrained (`check_coverage`) and emits structured diagnostics (`not_checked_diagnostic`, `unsupported_format_diagnostic`) for unchecked or incompatible constraint files.
- **Configurable Vivado bitstream XDC (`default_bitstream_xdc`, `default_board_bitstream_xdc`):** Supplies the default `[current_design]` Vivado bitstream XDC snippet per board/SPI bus width while letting projects override or clear it freely via `to_xdc_with_bitstream_xdc`.
- **Native constraint export:** Translates validated ACF `ConstraintSet`s into vendor and open-source FPGA constraint formats:
  - `to_xdc` / `to_xdc_with_bitstream_xdc` — Xilinx Design Constraints (`.xdc`) for Vivado / Artix-7.
  - `to_pcf` — Physical Constraints File (`.pcf`) for Lattice iCE40 / IceStorm / iCEcube2.
  - `to_sdc` — Synopsys Design Constraints (`.sdc`) for timing/clock constraints.

## Key Modules

- `src/model.rs` — Constraint AST-to-model types, top-level port descriptors, and format enums.
- `src/check/` — Semantic validation of ACF files (`mod.rs`), pin lookups (`pin.rs`), and pin/clock attributes (`attrs.rs`).
- `src/export.rs` — Default bitstream XDC helpers and exporters (`to_xdc`, `to_xdc_with_bitstream_xdc`, `to_pcf`, `to_sdc`).

## Workspace Role

Depends on `acf_syntax`, `alchitry_boards`, and `alchitry_diagnostics`. Used by `alchitry_project`, `alchitry_build`, `alchitry_lsp`, and `alchitry_sim`.
