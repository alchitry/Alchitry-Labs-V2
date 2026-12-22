# alchitry_sim

HDL simulation engine, cocotb Python testbench runner, SystemVerilog testbench runner, interactive board simulator, and waveform loader.

## Responsibilities

- **Simulation staging & manifests (`stage`, `manifest`):** Translates and stages Lucid/SystemVerilog designs along with required FPGA primitive simulation models and produces `sim_manifest.json` (`SimManifest`, `ManifestBuilder`, `NameMap`) describing modules, port shapes, simulator binaries, and trace settings (`Trace`: FST, VCD, none).
- **Simulator resolution (`simulator`):** Resolves and validates Icarus Verilog (`icarus`) and Verilator (`verilator`) executables from the managed `alchitry_toolchain` or host environment (`resolve_simulator`, `require`).
- **Automated testbench execution (`run`, `py_driver`, `sv_bench`, `report`):**
  - Runs Python `cocotb` tests using the bundled `python/` (`alchitry` helper package) with filtering, parallelism, cancellation, and live streaming events (`SimulationEvent`, `PyDriverEvent`).
  - Detects and executes standalone SystemVerilog testbenches (`detect_sv_bench_top`, `run_sv_bench`).
  - Produces structured test reports (`RunSummary`, `TestReport`, `TestStatus`).
- **Interactive board simulation (`interactive`, `harness`):** Generates a SystemVerilog simulation harness (`generate_harness_sv`, `build_harness`), binds top-level ports to physical Alchitry board and Io V1/V2 element pins (LEDs, DIP switches, buttons, 7-segment displays), and drives a live interactive simulation loop (`InteractiveSim`, `SimCommand`, `BoardSnapshot`).
- **Waveform loading (`waveform`):** Loads FST/VCD trace files via `wellen`, reconstructs Lucid signal hierarchies/groups using the `NameMap`, decodes 4-state bit transitions (`BitState`, `Transition`), and formats values/timestamps for waveform visualization (`LoadedWaveform`, `WaveGroup`, `WaveSignal`).
- **Python testbench checking (`ty_checker`):** Implements `alchitry_project::PythonChecker` using managed `ty` plus Alchitry-specific `@alchitry.target` validation.

## Key Modules

- `src/stage.rs`, `src/manifest.rs`, `src/simulator.rs` — Design staging, manifest generation, and simulator selection.
- `src/run.rs`, `src/py_driver.rs`, `src/sv_bench.rs`, `src/sim_runner.rs`, `src/report.rs` — Test discovery, execution, and reporting.
- `src/harness.rs`, `src/interactive.rs` — Live interactive board simulation and pin bindings.
- `src/waveform.rs` — FST/VCD loading and Lucid signal mapping.
- `src/ty_checker.rs` — `ty`-backed Python diagnostics for test files.
- `python/` — Bundled `alchitry` Python helper package for cocotb testbenches.

## Workspace Role

Depends on `alchitry_boards`, `alchitry_build`, `alchitry_constraints`, `alchitry_diagnostics`, `alchitry_project`, `alchitry_toolchain`, `lucid_analysis`, `lucid_sv`, and `sv_adapter`. Consumed by `alchitry_cli`, `alchitry_lsp`, and `alchitry_gui`.
