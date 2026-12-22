# sv_adapter

Adapter around `astli` providing SystemVerilog/Verilog preprocessing, semantic analysis, linting, symbol indexing, and formatting for the Alchitry Labs workspace.

## Responsibilities

- **Preprocessing & semantic analysis:** Runs `astli`'s preprocessor, parser, HIR lowering, and design elaboration across project SystemVerilog/Verilog sources and headers (`analyze`), returning a unified `SvAnalysis`.
- **Diagnostic translation & linting:** Converts `astli` parse, semantic, and lint diagnostics (with waiver support) into `alchitry_diagnostics::Diagnostic` values, filtering known external/Lucid modules and optionally suppressing diagnostics on stub/primitive files (`SvOptions`).
- **Panic isolation:** Wraps `astli` execution in `catch_unwind` so internal analyzer failures surface as a structured `SV0000` diagnostic instead of crashing the IDE, LSP, or CLI.
- **Module interface extraction:** Extracts SystemVerilog `module` definitions, parameters (with default bit values), and typed/parameter-dependent ports (`SvModule`, `SvParam`, `SvPort`) so Lucid modules can instantiate and type-check against Verilog/SystemVerilog modules and FPGA primitives.
- **Symbol occurrence indexing:** Collects declarations and references (`SvOccurrence`, `SvSymbolKey`) for modules, ports, parameters, and local symbols to power go-to-definition, find references, document highlights, and rename.
- **Formatting & debugging:** Exposes `format` (via `astli::fmt`) and `debug_tree` for CLI/editor use.

## Key Modules

- `src/lib.rs` — Complete adapter implementation (`analyze`, `format`, `debug_tree`, interface/occurrence extraction, and diagnostic conversion).

## Workspace Role

Depends only on `alchitry_diagnostics` (plus `astli` and `text-size`). Isolates the rest of the workspace (`alchitry_project`, `alchitry_sim`, `alchitry_cli`) from direct `astli` API details.
