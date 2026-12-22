# alchitry_library

Embedded component library, project template catalog, MIG core configurations, and FPGA primitive stub/model store.

## Responsibilities

- **Built-in & user component library:** Embeds Alchitry's standard Lucid/Verilog/constraint components (`library/components`) and merges them with optional user component directories (`ComponentLibrary`), parsing `/** ... **/` metadata headers (name, description, supported boards) and resolving components by virtual or relative path.
- **Component catalog metadata:** Indexes library components with dependency and categorization info (`catalog::LibraryComponent`) for browsing and adding components in the IDE.
- **Project templates & scaffolding:** Embeds starter project templates (`list_templates`), validates project names (`validate_project_name`), checks board compatibility, and materializes new `.alp` projects atomically via a staging directory (`create_project`).
- **FPGA primitive stubs & feature-gated simulation models:**
  - Always provides lightweight declaration-only Verilog stubs (`primitive_stubs`) for Xilinx 7-Series and Lattice iCE40 primitives (used for semantic analysis).
  - Behind the optional `sim-models` Cargo feature, embeds gzip-compressed Xilinx Unisim and iCE40 simulation models (`primitive_model`, `primitive_models`), keeping non-simulation builds (such as `alchitry_lsp` and `alchitry_build`) small and fast to compile.
- **MIG IP configurations:** Supplies embedded Xilinx MIG `.prj` configuration files per Artix-7 board (`mig_project`).

## Key Modules

- `src/lib.rs` — `ComponentLibrary`, `Component`, `Template`, `list_templates`, `create_project`, primitive stub/model loaders, and `mig_project`.
- `src/catalog.rs` — Structured `LibraryComponent` catalog representation and dependency inspection.
- `build.rs` — Build-time packaging of project templates and (when `feature = "sim-models"` is enabled) gzip-compressed Xilinx primitive models into `OUT_DIR`.
- `library/` — Embedded components, project templates, MIG `.prj` files, and primitive Verilog stubs/models.

## Workspace Role

Depends on `alchitry_boards` and `lucid_syntax` (plus optional `flate2` under `sim-models`). Consumed by `alchitry_project`, `alchitry_build`, `alchitry_lsp`, `alchitry_cli`, and `alchitry_gui`; `alchitry_sim` enables `features = ["sim-models"]`.
