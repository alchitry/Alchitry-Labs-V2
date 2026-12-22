# alchitry_project

Workspace and project orchestration layer for Alchitry Labs (`.alp`) projects, uniting Lucid, SystemVerilog, ACF constraints, Vivado IP cores (`.xci`), and Python testbenches.

## Responsibilities

- **Project loading & `.alp` format:** Parses and serializes `.alp` project files (`ProjectInfo`, `ProjectFileInfo`, `IpCoreInfo`), loads project sources, constraints, library components, IP stubs/cores, and device primitives into a unified `Workspace`.
- **Multi-language workspace coordination:** Manages open/disk files across Lucid, SystemVerilog/Verilog, headers, ACF/native constraints, Python tests, `.alp`, and `.xci` (`Language`, `FileRole`), keeping `lucid_analysis`'s `salsa` database, `sv_adapter`'s SystemVerilog analysis, ACF parses, and optional `PythonChecker` synchronized.
- **Project mutations:** Implements safe file and project operations (`create_project_file`, `register_project_file`, `rename_project_file`, `delete_project_file`, `add_project_components`, `set_project_board`, `save_project_as`, `sync_project_ip_cores`, `delete_project_ip_core`).
- **Vivado IP core inspection:** Parses `.xci` IP core metadata (`xci`), checks FPGA part mismatches (`IP_PART_MISMATCH`), and discovers IP stub/simulation files.
- **Cross-language IDE intelligence:** Aggregates diagnostics across all languages (`diagnostics`), cross-language symbol occurrences (`SymbolOccurrence`, `SymbolKey`) for go-to-definition/references/rename, hover info (`WorkspaceHover`), and code completions (`WorkspaceCompletion`).
- **Testbench & build inputs:** Extracts module declarations and generates starter Python/SystemVerilog testbench templates (`testbench`), exposes `BuildInputs` and `SimInterface` for builds and simulation, and provides optional LSP type conversions (`lsp_convert`, enabled via the `lsp` feature).

## Key Modules

- `src/workspace.rs` — Central `Workspace` state, file upsert/removal, formatting, and analysis coordination.
- `src/alp.rs`, `src/project_ops.rs`, `src/xci.rs` — `.alp` project schema, project/file mutations, and `.xci` IP core parsing.
- `src/diagnostics.rs`, `src/symbols.rs`, `src/hover.rs`, `src/completion.rs` — Unified diagnostics and editor intelligence.
- `src/python.rs`, `src/testbench.rs` — `PythonChecker` trait and testbench template/declaration helpers.
- `src/lsp_convert.rs` — Optional (`feature = "lsp"`) conversions to `lsp-types`.

## Workspace Role

Sits above the language and hardware crates (`acf_syntax`, `alchitry_boards`, `alchitry_constraints`, `alchitry_diagnostics`, `alchitry_library`, `lucid_syntax`, `lucid_analysis`, `lucid_sv`, `sv_adapter`). Consumed by `alchitry_build`, `alchitry_sim`, `alchitry_lsp`, `alchitry_cli`, and `alchitry_gui`.
