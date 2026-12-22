# lucid_sv

Lucid-to-SystemVerilog translator that lowers analyzed Lucid designs into synthesizable and simulatable SystemVerilog.

## Responsibilities

- **Design translation:** Translates elaborated Lucid modules, globals, structs, enums, parameters, declarations, DFFs, module instances (including instance arrays), `always` blocks, statements, and expressions into SystemVerilog files (`translate`, `translate_with`).
- **Simulation vs. synthesis modes:** Supports `TranslateOptions` (such as `simulation: bool`) to adjust generated SystemVerilog where simulation behavior differs from synthesis.
- **Name legalization & source mapping:** Maps Lucid identifiers and module names to legal, collision-free SystemVerilog identifiers (`sv_signal_name`) and emits a JSON-serializable `NameMap` (`ModuleName`, `SignalName`) linking Lucid symbols and source byte ranges to generated SystemVerilog names for simulation and waveform inspection.
- **Width lowering:** Computes and emits exact SystemVerilog packed/unpacked bit widths and dimensions from analyzed Lucid types (`width`).
- **Translator diagnostics:** Reports any translation-time limitations or errors as `alchitry_diagnostics::Diagnostic` items.

## Key Modules

- `src/lib.rs` — Public entrypoints (`translate`, `translate_with`, `sv_signal_name`) and output types (`Translation`, `SvFile`, `NameMap`).
- `src/translate/` — Core translation passes (`module.rs`, `globals.rs`, `instances.rs`, `stmt.rs`, `expr.rs`, `types.rs`).
- `src/names.rs` — Identifier sanitization, disambiguation, and name-map recording.
- `src/width.rs` — Width and dimension translation helpers.

## Workspace Role

Depends on `lucid_syntax`, `lucid_analysis`, and `alchitry_diagnostics`. Used by `alchitry_build` to generate SystemVerilog for FPGA toolchains and by `alchitry_sim` to stage designs and map signals back to Lucid names.
