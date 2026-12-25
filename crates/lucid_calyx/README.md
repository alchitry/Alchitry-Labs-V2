# `lucid_calyx`

Embedded Calyx-backed HLS backend for Lucid V2 (`hls module`).

## Architecture

- **`src/primitives.rs` + `primitives/*.{futil,sv}`** — In-memory embedded synthesizable Calyx primitive signatures and SystemVerilog implementations (no external filesystem paths). Includes:
  - Common bit-manipulation, logical, unsigned/signed integer, combinational fixed-point (`std_fp_*`), and BRAM-inferring `seq_mem_d1` primitives.
  - **`TargetFamily::Ice40` (Alchitry Cu / Cu V2):** Compact multi-cycle shift-add integer and fixed-point multipliers and restoring divider.
  - **`TargetFamily::Artix7` (Alchitry Au / Au+ / Au V2 / Pt V2):** 3-stage DSP48E1-inferring integer and fixed-point multipliers (`@interval(3)`) and restoring divider.
- **`src/compile.rs`** — In-memory Calyx `PassManager` runner (`"all"` optimization + static-promotion + `cell-share` pipeline) and IR construction helpers (`new_ir_context`, `new_hls_component`).
- **`src/verilog.rs`** — Direct, deterministic SystemVerilog emitter from lowered `calyx_ir::Context` with deduplicated primitive emission (only used primitives are emitted), `_c_`-prefixed internal wires to prevent port name collisions, component-level `@go`/`@reset` mapped to Lucid HLS's public `start`/`rst` ports, and a 1-FF `start` pulse-latch + `busy` output so both 1-cycle `start` pulses and level-held `start` work seamlessly.
- **`src/spike.rs`** — Milestone 0 programmatic spike kernels (`gcd`, `dot_product`, and signed Q8.8 `fixed_mac`) used to validate simulation, `sv_adapter` parsing, Verilator linting, and iCE40/Artix-7 synthesis quality.
