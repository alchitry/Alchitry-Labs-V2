# alchitry_constraints

Semantic constraint checker, constraint data model, and toolchain constraint exporter for Alchitry Constraint Files (`.acf`) and native constraint formats.

## Responsibilities

- **Constraint data model:** Defines board-independent constraint structures (`ConstraintFile`, `ConstraintSet`, `PinConstraint`, `PinAttributes`, `PinPull`, `NativeBlock`, `PortPath`, `Selector`, `TopPorts`) and native format classification (`ConstraintFormat`: XDC, PCF, SDC).
- **ACF semantic validation:** Validates parsed `.acf` files against a target `Board` and top-level port list (`check_acf`), checking pin existence, pin/bank conflicts, pin directions, IO standard compatibility, VCCO/bank voltage rules, pull resistors, drive strength, slew rate, clocks, and attribute constraints.
- **Port coverage checking:** Verifies that top-level ports are properly constrained (`check_coverage`) and emits structured diagnostics (`not_checked_diagnostic`, `unsupported_format_diagnostic`) for unchecked or incompatible constraint files.
- **Native constraint export:** Translates validated ACF `ConstraintSet`s into vendor and open-source FPGA constraint formats:
  - `to_xdc` — Xilinx Design Constraints (`.xdc`) for Vivado / Artix-7.
  - `to_pcf` — Physical Constraints File (`.pcf`) for Lattice iCE40 / IceStorm / iCEcube2.
  - `to_sdc` — Synopsys Design Constraints (`.sdc`) for timing/clock constraints.

## Key Modules

- `src/model.rs` — Constraint AST-to-model types, top-level port descriptors, and format enums.
- `src/check/` — Semantic validation of ACF files (`mod.rs`), pin lookups (`pin.rs`), and pin/clock attributes (`attrs.rs`).
- `src/export.rs` — Exporters (`to_xdc`, `to_pcf`, `to_sdc`).

## Workspace Role

Depends on `acf_syntax`, `alchitry_boards`, and `alchitry_diagnostics`. Used by `alchitry_project` for live constraint diagnostics, `alchitry_build` for exporting constraints to synthesis/P&R tools, and `alchitry_sim` for mapping board IO pins in interactive simulation.
