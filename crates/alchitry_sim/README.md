# alchitry_sim

HDL simulation engine, cocotb Python testbench runner, SystemVerilog testbench runner, and interactive board simulator.

## Responsibilities

- **Simulation staging (`stage`):** Validates simulation constraints, translates Lucid sources with `simulation: true`, stages HDL sources, Vivado IP core simulation netlists/RTL (including MIG and `clk_wiz`) along with header include directories, and scans both user modules and staged IP sources to stage all required Xilinx Unisim / iCE40 primitive simulation models (`alchitry_library` `sim-models` feature) and `glbl.v`.
- **Manifests & simulator resolution (`manifest`, `simulator`):** Produces `sim_manifest.json` (`SimManifest`, `ManifestBuilder`, `NameMap`) with source/include paths, port shapes, and trace settings (`Trace`: FST, VCD, none), and resolves Icarus Verilog (`icarus`) and Verilator (`verilator`) binaries from `alchitry_toolchain`.
- **Automated testbench execution (`run`, `py_driver`, `sv_bench`, `sim_runner`, `report`):**
  - Runs Python `cocotb` tests using `alchitry_python::python_package_dir()` with filtering, parallelism, cancellation (via `alchitry_toolchain::process`), and streaming events (`SimulationEvent`, `PyDriverEvent`).
  - Detects and executes standalone SystemVerilog testbenches (`detect_sv_bench_top`, `run_sv_bench`).
  - Produces structured test reports (`RunSummary`, `TestReport`, `TestStatus`).
- **Interactive board simulation (`interactive`, `harness`):** Generates a SystemVerilog simulation harness (`generate_harness_sv`, `build_harness`), binds top-level ports to physical Alchitry board pins and `alchitry_boards::IoPinout` (Io V1/V2 LEDs, DIP switches, buttons, 7-segment displays), and drives a live interactive simulation loop (`InteractiveSim`, `SimCommand`, `BoardSnapshot`).

## Key Modules

- `src/stage.rs`, `src/manifest.rs`, `src/simulator.rs` — Simulation staging (including IP/MIG & transitive primitives), manifest generation, and simulator selection.
- `src/run.rs`, `src/py_driver.rs`, `src/sv_bench.rs`, `src/sim_runner.rs`, `src/report.rs` — Test discovery, compilation/execution, and reporting.
- `src/harness.rs`, `src/interactive.rs` — Live interactive board simulation and pin bindings.

## Workspace Role

Sibling peer to `alchitry_build` (no dependency on `alchitry_build`). Depends on `alchitry_boards`, `alchitry_constraints`, `alchitry_diagnostics`, `alchitry_library` (`features = ["sim-models"]`), `alchitry_project`, `alchitry_python`, `alchitry_toolchain`, `alchitry_waveform`, `lucid_analysis`, `lucid_sv`, and `sv_adapter`. Consumed by `alchitry_cli` and `alchitry_gui`.
