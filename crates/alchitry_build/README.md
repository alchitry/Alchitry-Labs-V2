# alchitry_build

FPGA build pipeline, synthesis source staging, vendor/open-source toolchain orchestration, Vivado IP core management, and build report parsing.

## Responsibilities

- **Build staging (`prepare`, `stage_sources`):** Checks project diagnostics, translates Lucid sources to SystemVerilog via `lucid_sv`, exports ACF constraints to XDC (injecting project `bitstreamXdc` overrides or board defaults) / PCF / SDC via `alchitry_constraints`, stages HDL/constraint/IP assets into a build directory, and generates toolchain build scripts.
- **Multi-backend bitstream compilation (`build`, `run_prepared`):** Runs synthesis, place-and-route, and bitstream generation across four backend paths:
  - **Xilinx Vivado** (`Artix7Backend::Vivado`) for Artix-7 boards (Au, Au+, Au V2, Pt V2).
  - **openXC7 / Yosys / nextpnr** (`Artix7Backend::OpenSource`, `xray.rs`) for open-source Artix-7 builds.
  - **Lattice iCEcube2** (`Ice40Backend::IceCube`, `icecube.rs`) for iCE40 boards (Cu, Cu V2).
  - **Project IceStorm / Yosys / nextpnr-ice40** (`Ice40Backend::OpenSource`, `icestorm.rs`) for open-source iCE40 builds.
- **Vivado IP core workflows (`ip`):** Generates TCL scripts and drives Vivado to launch the IP catalog (`open_ip_catalog`), generate board-specific MIG memory cores (`generate_mig_core`), initialize template IP cores (`initialize_template_ip_cores`), and regenerate IP cores (`regenerate_ip_cores`).
- **Timing, utilization, and freshness tracking:** Parses timing and resource utilization reports from Vivado, iCEcube2, and `nextpnr` JSON (`timing`, `utilization`, `read_build_reports`), and checks whether an existing bitstream is up-to-date relative to project inputs (`freshness`, `bitstream_status`, `is_bitstream_stale`).
- **Vendor tool discovery (`tools`):** Auto-detects installed Vivado and iCEcube2 directories, executables, and license files across platforms.

## Key Modules

- `src/stage.rs`, `src/scripts.rs` — Source/constraint/IP staging and Vivado/iCEcube2 script generation.
- `src/runner.rs`, `src/icecube.rs`, `src/icestorm.rs`, `src/xray.rs` — Backend build execution and bitstream packaging.
- `src/ip.rs` — Vivado IP catalog, MIG generation, and IP regeneration helpers.
- `src/tools.rs` — Vendor tool detection.
- `src/timing.rs`, `src/utilization.rs`, `src/freshness.rs` — Report parsers and bitstream staleness checks.

## Workspace Role

Depends on `alchitry_boards`, `alchitry_constraints`, `alchitry_diagnostics`, `alchitry_library`, `alchitry_project`, `alchitry_toolchain` (including `alchitry_toolchain::process`), and `lucid_sv`. Cleanly decoupled from `alchitry_sim`; used by `alchitry_cli`, `alchitry_lsp`, and `alchitry_gui`.
