# alchitry_lsp

Language Server Protocol (LSP) server and `lsp-types` conversion layer for Lucid, SystemVerilog, ACF constraint files, Python testbenches, and Alchitry projects.

## Responsibilities

- **LSP transport & lifecycle (`server`, `state`):** Runs the JSON-RPC LSP event loop over stdio or an arbitrary `lsp_server::Connection` (`run_stdio`, `run`), tracking open text documents, disk-backed workspace files, watched `.alp`/source changes, configuration updates, and virtual `alchitry-component:/` URIs.
- **LSP type conversions (`lsp_convert`):** Converts between `alchitry_diagnostics` / `alchitry_project` coordinates, diagnostics, completions, and hovers and `lsp-types` (`to_lsp_position`, `from_lsp_position`, `to_lsp_range`, `from_lsp_range`, `to_lsp_completion`, `to_lsp_hover`, `to_lsp_diagnostic`). Shared by the LSP server and `alchitry_gui`.
- **Live diagnostics publishing (`diagnostics`):** Recomputes workspace diagnostics (Lucid syntax/semantics, SystemVerilog analysis/linting, ACF constraints, project checks, and Python testbench diagnostics via `alchitry_python::TyChecker`) and publishes them via `textDocument/publishDiagnostics`.
- **Standard LSP language features (`handlers`):**
  - `textDocument/completion` (with `.` and `:` triggers)
  - `textDocument/hover`
  - `textDocument/definition`
  - `textDocument/references`
  - `textDocument/documentHighlight`
  - `textDocument/prepareRename` and `textDocument/rename`
  - `textDocument/formatting`
- **Custom Alchitry protocol extensions:**
  - `alchitry/projectInfo` and `alchitry/projectChanged` notifications for project metadata/board/top-module sync.
  - `alchitry/componentSource` for resolving read-only built-in library component sources.
  - `alchitry/build` and `alchitry/cancelBuild` for launching and cancelling FPGA builds directly from external editors (such as the VS Code extension).

## Key Modules

- `src/server.rs` — Server initialization, capabilities, message dispatch loop, and `run_stdio`/`run`.
- `src/state.rs` — `ServerState`, workspace scanning, URI/path normalization, and active build handle.
- `src/handlers.rs` — Standard LSP request handlers and `alchitry/*` custom requests.
- `src/diagnostics.rs` — Converting and publishing diagnostics per document URI.
- `src/lsp_convert.rs` — Public conversion helpers between workspace types and `lsp-types`.

## Workspace Role

Depends on `alchitry_boards`, `alchitry_build`, `alchitry_constraints`, `alchitry_diagnostics`, `alchitry_library` (without `sim-models`), `alchitry_project`, and `alchitry_python` (no dependency on `alchitry_sim`). Exposed through `alchitry lsp` in `alchitry_cli` and reused by `alchitry_gui` for `lsp_convert`.
