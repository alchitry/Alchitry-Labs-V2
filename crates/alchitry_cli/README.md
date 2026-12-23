# alchitry_cli

Command-line interface (binary name: `alchitry`) for parsing, checking, translating, building, programming boards, simulating, managing toolchains, and running the LSP server for Alchitry projects.

## Responsibilities

- **Unified CLI entry point:** Parses command-line flags and dispatches subcommands (`main.rs`, `cli.rs`), handling `Ctrl-C` cancellation for long-running builds, simulations, and toolchain downloads.
- **LSP server host (`alchitry lsp`):** Launches `alchitry_lsp::run_stdio()` for editor integrations.
- **Syntax inspection (`alchitry parse`):** Lexes and parses individual `.luc`, `.acf`, or `.sv`/`.v` files, printing token streams (`--tokens`) and syntax trees.
- **Static checking (`alchitry check`):** Loads `.alp` projects or ad-hoc source/constraint files with optional `--board`, `--top`, `--components`, `--extern`, `--no-lint`, and `--format short|rich` rendering.
- **Project inspection (`alchitry project`):** Reads and summarizes `.alp` project metadata, files, board, and component resolution.
- **Translation & FPGA builds (`alchitry translate`, `alchitry build`):** Translates Lucid projects to SystemVerilog (`translate`) or runs full FPGA builds (`build`) with Vivado, iCEcube2, or open-source (`--oss`) backends and configurable parallelism (`--jobs`).
- **Board programming & hardware discovery (`alchitry load`, `alchitry erase`, `alchitry boards`):** Lists connected Alchitry boards (`boards`), loads a `.bit` (Artix-7), `.bin`, or built `.alp` project bitstream to RAM or SPI flash (`load [--board] [--index] [--ram | --flash] [--backend d2xx|libusb]`), and erases flash (`erase`) via `alchitry_interface`.
- **Simulation (`alchitry sim`):** Runs cocotb Python and SystemVerilog testbenches against `.alp` projects or standalone files with test filters (`-k`), simulator selection (`icarus`/`verilator`), waveform tracing (`fst`/`vcd`/`none`), parallel jobs, and JSON test reports (`--report`).
- **Toolchain management (`alchitry toolchain`):** Manages open-source toolchains and `ty` (`status`, `install`, `update`, `use`, `remove`, `ty status|install`).

## Key Modules

- `src/main.rs` — Binary entry point and subcommand routing.
- `src/cli.rs` — Shared argument parsing helpers, workspace loading, and file discovery.
- `src/commands/` — Subcommand implementations (`check.rs`, `project.rs`, `build.rs`, `load.rs`, `sim.rs`, `toolchain.rs`).

## Workspace Role

Top-level CLI binary aggregating `acf_syntax`, `lucid_syntax`, `sv_adapter`, `alchitry_boards`, `alchitry_diagnostics`, `alchitry_interface`, `alchitry_library`, `alchitry_project`, `alchitry_python`, `alchitry_toolchain`, `alchitry_build`, `alchitry_sim`, and `alchitry_lsp`.
