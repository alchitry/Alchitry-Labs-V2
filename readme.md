# Alchitry Labs V2

Welcome to the Alchitry Labs V2 repo!

This repo hosts the code and stable releases (post 2.0.52).

For beta releases, head over to the [beta repository](https://github.com/alchitry/Alchitry-Labs-V2-Beta).

For nightly releases, head over to the [nightly repository](https://github.com/alchitry/Alchitry-Labs-V2-Nightly).

## Overview

Alchitry Labs V2 is an IDE, CLI, language server (LSP), and MCP server for writing, simulating, building, and loading FPGA projects for Alchitry development boards.

Starting with V2.1, Alchitry Labs is written in native **Rust** with a GPU-accelerated desktop UI built on **GPUI** (`alchitry-labs`) and a unified command-line tool (`alchitry`). It replaces the earlier Kotlin/JVM + Jetpack Compose rewrite of the [original Alchitry Labs](https://github.com/alchitry/Alchitry-Labs), bringing native startup speed, unified incremental language analysis across the IDE/CLI/LSP/MCP, built-in simulation and waveform inspection, and managed open-source FPGA toolchains.

## Features

- **Desktop IDE (`alchitry-labs`):**
  - Native GPUI workspace with dockable panels, project tree, component library browser, new project wizard, and timing/resource utilization summaries.
  - Multi-language code editor with syntax highlighting, live diagnostics, formatting, hover info, completions, go-to-definition, find references, rename, code folding, and minimap for Lucid (`.luc`), SystemVerilog/Verilog (`.sv`, `.v`), Alchitry Constraint Files (`.acf`), and Python testbenches (`.py`).
  - Integrated **waveform viewer** supporting FST and VCD traces with Lucid signal hierarchy/name mapping, multiple radices, and analog plotting.
  - **Interactive board simulation** with live visual Alchitry board and Io element (V1/V2) LEDs, DIP switches, buttons, and 7-segment displays.
  - Hardware tools including board programming/erasing (RAM and SPI flash), a **UART serial terminal**, and an interactive **Register Interface** panel.
- **Languages & Constraints:**
  - **Lucid V2:** Lossless parser (`rowan`), incremental `salsa`-based semantic analyzer and elaborator, and synthesizable/simulatable SystemVerilog translator.
  - **Lucid HLS:** Embedded Calyx-backed high-level synthesis (`hls module` / `hls pipeline`) targeting both Artix-7 (DSP48E1) and iCE40.
  - **SystemVerilog / Verilog:** Integrated preprocessing, semantic analysis, linting, and formatting via `astli`.
  - **Alchitry Constraint Files (`.acf`):** Pin, bank voltage, IO standard, clock, and coverage validation with export to Xilinx `.xdc`, Lattice `.pcf`, and `.sdc`.
- **Simulation & Managed Toolchains:**
  - Runs Python **cocotb** (using the bundled `alchitry` helper package) and standalone SystemVerilog testbenches on **Icarus Verilog** or **Verilator**.
  - Built-in toolchain manager for pinned **OSS CAD Suite** (`sim` and `ice40` profiles), **openXC7** (`artix7` open-source synthesis/P&R), and **ty** (Python testbench type checking), plus auto-detection for Xilinx **Vivado** and Lattice **iCEcube2**.
- **External Editor & AI Integrations:**
  - **LSP Server (`alchitry lsp`)** and companion **VS Code extension** (see [`editors/vscode/README.md`](editors/vscode/README.md)).
  - **MCP Server (`alchitry mcp`)** exposing project checks, Lucid/board/component docs, simulation, waveform queries, FPGA builds, and optional hardware commands (`--allow-hardware`).

## Supported Boards & Toolchains

| Board | FPGA Family | FPGA Part | Supported Build Backends |
| --- | --- | --- | --- |
| Alchitry Cu | Lattice iCE40 | `ICE40HX8K-CB132IC` | Open-source (Yosys + `nextpnr-ice40` / IceStorm), Lattice iCEcube2 |
| Alchitry Cu V2 | Lattice iCE40 | `ICE40HX8K-CB132IC` | Open-source (Yosys + `nextpnr-ice40` / IceStorm), Lattice iCEcube2 |
| Alchitry Au | Xilinx Artix-7 | `xc7a35tftg256-1` | Xilinx Vivado, Open-source (openXC7) |
| Alchitry Au+ | Xilinx Artix-7 | `xc7a100tftg256-1` | Xilinx Vivado, Open-source (openXC7) |
| Alchitry Au V2 35T | Xilinx Artix-7 | `xc7a35tftg256-2` | Xilinx Vivado, Open-source (openXC7) |
| Alchitry Au V2 50T | Xilinx Artix-7 | `xc7a50tftg256-2` | Xilinx Vivado, Open-source (openXC7) |
| Alchitry Pt V2 100T | Xilinx Artix-7 | `xc7a100tfgg484-2` | Xilinx Vivado, Open-source (openXC7) |
| Alchitry Pt V2 200T | Xilinx Artix-7 | `xc7a200tfbg484-2` | Xilinx Vivado, Open-source (openXC7) |

Alchitry Io (V1 and V2) elements are supported in constraints and interactive board simulation, and Alchitry Ft / Ft+ (FT600/FT601) USB interfaces are supported via `alchitry_interface`.

### Platform Support

Prebuilt native packages target **Linux (`x86_64`, `aarch64`)**, **macOS (`arm64`, macOS 13.0+)**, and **Windows (`x86_64`)**:

- Managed open-source simulation (`sim`) and iCE40 (`ice40`) toolchains are available on all four platforms.
- Managed open-source Artix-7 (`artix7` / openXC7) builds are available on `linux-x64`, `darwin-arm64`, and `windows-x64`.
- Vendor toolchains (Xilinx Vivado and Lattice iCEcube2) are not bundled and are supported by their vendors on Linux and Windows only.

## Building from Source

### Prerequisites

- **Rust:** Install the latest stable Rust toolchain via [rustup](https://rustup.rs/) (workspace MSRV is `1.95`; `alchitry_gui` requires `1.100`+).
- **Linux:** Install the system build and GPU/USB libraries (Debian/Ubuntu example):
  ```bash
  sudo apt-get update
  sudo apt-get install -y \
    cmake pkg-config gcc g++ clang \
    libfontconfig-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev \
    libx11-xcb-dev libssl-dev libzstd-dev libasound2-dev libudev-dev libvulkan1
  ```
  For non-root USB access to Alchitry boards on Linux, install [`install/99-alchitry.rules`](install/99-alchitry.rules) to `/etc/udev/rules.d/99-alchitry.rules` and reload udev rules (`sudo udevadm control --reload-rules && sudo udevadm trigger`).
- **macOS:** Xcode Command Line Tools (`xcode-select --install`).
- **Windows:** Visual Studio Build Tools (MSVC). If running Verilator simulations from source, install MSYS2 UCRT64 `g++`, `make`, and `zlib` (`mingw-w64-ucrt-x86_64-gcc`, `mingw-w64-ucrt-x86_64-make`, `mingw-w64-ucrt-x86_64-zlib`).

### Running the IDE and CLI

```bash
# Run the GPUI desktop IDE (binary: alchitry-labs)
cargo run -p alchitry_gui

# Run the CLI (binary: alchitry)
cargo run -p alchitry_cli -- boards
```

### Installing Development Toolchains

To run simulations and open-source FPGA build tests locally, install the pinned OSS CAD Suite (and openXC7 on supported hosts) into the repository's dev store (`target/`):

```bash
cargo xtask toolchain
```

You can optionally install `ty` for Python testbench type checking:

```bash
cargo run -p alchitry_cli -- toolchain ty install
```

### Formatting, Linting, and Tests

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
```

## CLI Quick Reference

The `alchitry` CLI provides headless access to the same core engine used by the IDE:

| Command | Description |
| --- | --- |
| `alchitry check <paths...>` | Parse and type-check an `.alp` project or standalone `.luc`/`.sv`/`.acf` files |
| `alchitry project <file.alp>` | Summarize project metadata, board, top module, and resolved files |
| `alchitry translate <file.alp>` | Translate Lucid sources to SystemVerilog |
| `alchitry build <file.alp>` | Build an FPGA bitstream using Vivado, iCEcube2, or open-source (`--oss`) backends |
| `alchitry timing <file.alp>` | Inspect timing reports from a completed build |
| `alchitry sim <project.alp \| paths...>` | Run cocotb Python or SystemVerilog testbenches (`--simulator icarus\|verilator`, `--trace fst\|vcd\|none`) |
| `alchitry boards` | List connected Alchitry boards |
| `alchitry load <file.bit \| file.bin \| project.alp>` | Load a bitstream to FPGA RAM (`--ram`) or SPI flash (`--flash`) |
| `alchitry erase` | Erase onboard SPI flash |
| `alchitry toolchain <status\|install\|update\|use\|remove\|ty\|git>` | Manage installed open-source toolchains and helper tools |
| `alchitry lsp` | Start the Language Server Protocol server over stdio |
| `alchitry mcp` | Start the Model Context Protocol server over stdio |

## VS Code Extension

The companion **Alchitry HDL** extension in [`editors/vscode/`](editors/vscode/) connects VS Code to `alchitry lsp` for syntax highlighting, diagnostics, formatting, navigation, rename, and project builds.

```bash
npm --prefix editors/vscode ci
npm --prefix editors/vscode run compile
```

See [`editors/vscode/README.md`](editors/vscode/README.md) for F5 debugging and `.vsix` packaging instructions.

## Packaging & Releases

Installable packages for Linux, macOS, and Windows (bundling both `alchitry-labs` and `alchitry`) are built and published with [Hydraulic Conveyor](https://conveyor.hydraulic.dev/) using `conveyor.conf`, `stable.conf`, and `beta.conf`, alongside `cargo xtask` automation (`stage`, `conveyor`, `update-aur`, `publish`, `dist`).

See [`packaging/README.md`](packaging/README.md) and [`xtask/README.md`](xtask/README.md) for local packaging commands, signing secrets, and GitHub Actions release workflows.

## Repository Structure

- **Applications & Integrations**
  - [`crates/alchitry_gui`](crates/alchitry_gui/README.md) — GPUI desktop IDE (`alchitry-labs`)
  - [`crates/alchitry_cli`](crates/alchitry_cli/README.md) — Command-line interface (`alchitry`)
  - [`crates/alchitry_lsp`](crates/alchitry_lsp/README.md) — Language Server Protocol server and `lsp-types` conversions
  - [`crates/alchitry_mcp`](crates/alchitry_mcp/) — Local stdio and hosted HTTP Model Context Protocol server
  - [`editors/vscode`](editors/vscode/README.md) — VS Code extension
- **Languages & Project Model**
  - [`crates/lucid_syntax`](crates/lucid_syntax/README.md) — Lossless Lucid lexer, parser, AST, and formatter
  - [`crates/lucid_analysis`](crates/lucid_analysis/README.md) — Incremental `salsa` semantic analyzer and elaborator
  - [`crates/lucid_sv`](crates/lucid_sv/README.md) — Lucid-to-SystemVerilog translator and name map generator
  - [`crates/lucid_calyx`](crates/lucid_calyx/README.md) — Calyx-backed Lucid HLS compiler
  - [`crates/sv_adapter`](crates/sv_adapter/README.md) — SystemVerilog/Verilog analysis, linting, and formatting adapter (`astli`)
  - [`crates/acf_syntax`](crates/acf_syntax/README.md) — Lossless `.acf` lexer, parser, AST, and formatter
  - [`crates/alchitry_constraints`](crates/alchitry_constraints/README.md) — Semantic constraint checker and `.xdc`/`.pcf`/`.sdc` exporter
  - [`crates/alchitry_diagnostics`](crates/alchitry_diagnostics/README.md) — Unified diagnostics model and short/rich renderers
  - [`crates/alchitry_project`](crates/alchitry_project/README.md) — `.alp` project loader, workspace orchestrator, and cross-language IDE queries
- **Hardware, Toolchains, Simulation & Support**
  - [`crates/alchitry_boards`](crates/alchitry_boards/README.md) — Supported board catalog, pinout tables, Io pinouts, and IO standards
  - [`crates/alchitry_library`](crates/alchitry_library/README.md) — Embedded component library, project templates, MIG configs, and FPGA primitives
  - [`crates/alchitry_interface`](crates/alchitry_interface/README.md) — USB/FTDI/JTAG/SPI board programming, serial, FT600/601, and Register Interface protocol
  - [`crates/alchitry_toolchain`](crates/alchitry_toolchain/README.md) — Managed OSS CAD Suite, openXC7, and `ty` installer/store and subprocess runner
  - [`crates/alchitry_build`](crates/alchitry_build/README.md) — Multi-backend FPGA build pipeline, Vivado IP workflows, and report parsers
  - [`crates/alchitry_sim`](crates/alchitry_sim/README.md) — cocotb/SystemVerilog testbench runner and interactive board simulation engine
  - [`crates/alchitry_python`](crates/alchitry_python/README.md) — Bundled `alchitry` cocotb helper package and `ty` Python type checker
  - [`crates/alchitry_waveform`](crates/alchitry_waveform/README.md) — FST/VCD waveform loader, Lucid layout mapper, and radix formatters
  - [`crates/alchitry_analytics`](crates/alchitry_analytics/) — Opt-in usage analytics (Aptabase) and crash reporting (Sentry)
- **Tooling & Packaging**
  - [`xtask`](xtask/README.md) — Workspace automation (`toolchain`, `dist`, `stage`, `conveyor`, `update-aur`, `publish`)
  - [`packaging`](packaging/README.md) — Hydraulic Conveyor packaging docs and version helper
  - [`install`](install/) — Linux udev rules (`99-alchitry.rules`)

## License

Alchitry Labs V2 is licensed under the **GNU General Public License v3.0** (`GPL-3.0-only`). See [`license.md`](license.md) for the full license text.
