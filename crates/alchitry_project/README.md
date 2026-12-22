# alchitry_project

Protocol-agnostic workspace and project orchestration layer for Alchitry Labs (`.alp`) projects, uniting Lucid, SystemVerilog, ACF constraints, Vivado IP cores (`.xci`), and Python testbenches.

## Responsibilities

- **Project loading & `.alp` format (`V1.0`–`V1.4`):** Validates the project `"type"` version (`ProjectVersion`, `check_project_version`) before parsing project contents, rejecting incompatible or missing versions with `P0003`. Parses `.alp` project files (`ProjectInfo`, `ProjectFileInfo`, `IpCoreInfo`, optional `bitstreamXdc`), loading project sources, constraints, library components, IP stubs/cores, and device primitive stubs into a unified `Workspace`.
- **Multi-language workspace coordination:** Manages open/disk files across Lucid, SystemVerilog/Verilog, headers, ACF/native constraints, Python tests, `.alp`, and `.xci` (`Language`, `FileRole`), keeping `lucid_analysis`'s `salsa` database, `sv_adapter`'s SystemVerilog analysis, ACF parses, and pluggable `PythonChecker` synchronized.
- **Project mutations & upgrades:** Implements safe file and project operations (`create_project_file`, `register_project_file`, `rename_project_file`, `delete_project_file`, `add_project_components`, `set_project_board`, `set_project_bitstream_xdc`, `save_project_as`, `sync_project_ip_cores`, `delete_project_ip_core`, `upgrade_project`). Rejects incompatible versions before mutating, migrates `V1.0`–`V1.3` projects to `V1.4`, and writes all saved `.alp` project files with version `V1.4` (`"bitstreamXdc"` is persisted only when it deviates from the board default).
- **Vivado IP core inspection:** Parses `.xci` IP core metadata (`xci`), checks FPGA part mismatches (`IP_PART_MISMATCH`), and discovers IP stub, netlist, `sim/`, and MIG `rtl/` simulation sources.
- **Cross-language IDE intelligence:** Aggregates diagnostics across all languages (`diagnostics`), cross-language symbol occurrences (`SymbolOccurrence`, `SymbolKey`) for go-to-definition/references/rename, hover info (`WorkspaceHover`), and code completions (`WorkspaceCompletion`).
- **Testbench & build inputs:** Extracts module declarations and generates starter Python/SystemVerilog testbench templates (`testbench`), and exposes `BuildInputs`, `SimInterface`, and `effective_bitstream_xdc()` for builds and simulation.

## Key Modules

- `src/workspace.rs` — Central `Workspace` state, file upsert/removal, formatting, and analysis coordination.
- `src/alp.rs`, `src/project_ops.rs`, `src/xci.rs` — `.alp` project schema, project/file mutations, and `.xci` IP core parsing.
- `src/diagnostics.rs`, `src/symbols.rs`, `src/hover.rs`, `src/completion.rs` — Unified diagnostics and editor intelligence.
- `src/python.rs`, `src/testbench.rs` — `PythonChecker` trait, static `@alchitry.target` checks, and testbench templates.

## Workspace Role

Sits above the language and hardware crates (`acf_syntax`, `alchitry_boards`, `alchitry_constraints`, `alchitry_diagnostics`, `alchitry_library`, `lucid_syntax`, `lucid_analysis`, `lucid_sv`, `sv_adapter`). LSP conversions live in `alchitry_lsp::lsp_convert`, keeping `alchitry_project` free of `lsp-types`.
