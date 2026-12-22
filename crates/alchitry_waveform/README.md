# alchitry_waveform

Simulation-agnostic waveform data model, FST/VCD trace loader, Lucid signal hierarchy mapper, and value formatting utilities.

## Responsibilities

- **Waveform data model:** Defines `LoadedWaveform`, `WaveGroup`, `WaveSignal`, `Transition`, `BitState` (`0`/`1`/`X`/`Z`), `SignalValueKind`, `SignalRole`, `ValueRadix`, `PortShape`, and `Layout` (recursive bit-slice layouts for packed arrays and structs).
- **Direct programmatic construction:** Provides `LoadedWaveform::from_groups` with automatic primary clock period/rising-edge detection and empty-group pruning so both simulation traces and future on-chip hardware debugger captures can produce identical waveform views.
- **FST/VCD loading (`load_waveform`):** Reads FST and VCD files via `wellen`, supports both target-DUT (`ScopeStyle::Dut`) and top-level testbench (`ScopeStyle::Testbench`) scope layouts, expands packed arrays/structs via `PortShape`/`Layout`, and maps generated SystemVerilog signal names back to Lucid names using `lucid_sv::NameMap`.
- **Display formatting & navigation:** Provides radix formatting (`Hex`, `UnsignedDec`, `SignedDec`, `Binary`, `Ascii`, `Analog`), `format_time_ps`, edge-stepping (`prev_edge`/`next_edge`), and numeric range calculation for analog rendering.

## Key Modules

- `src/lib.rs` — Core waveform types, FST/VCD loader (`load_waveform`), `LoadedWaveform::from_groups`, Lucid name/layout expansion, and radix/time formatters.

## Workspace Role

Depends only on `lucid_sv` (for `NameMap`), `num-bigint`, `serde`, and `wellen`. Shared by `alchitry_sim`, `alchitry_gui`, and future on-chip debugger tools without pulling in simulator orchestration.
