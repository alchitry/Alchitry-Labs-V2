# alchitry_library

Embedded component library, project template catalog, MIG core configurations, and FPGA primitive stub/model store.

## Responsibilities

- **Built-in & user component library:** Embeds Alchitry's standard Lucid/Verilog/constraint components (`library/components`) and merges them with optional user component directories (`ComponentLibrary`), parsing `/** ... **/` metadata headers (name, description, supported boards) and resolving components by virtual or relative path.
- **Component catalog metadata:** Indexes library components with dependency and categorization info (`catalog::LibraryComponent`) for browsing and adding components in the IDE.
- **Project templates & scaffolding:** Embeds starter project templates (`list_templates`), validates project names (`validate_project_name`), checks board compatibility, and materializes new `.alp` projects atomically via a staging directory (`create_project`).
- **FPGA primitive stubs & simulation models:** Provides declaration-only Verilog stubs (`primitive_stubs`) for Xilinx 7-Series and Lattice iCE40 primitives (used for semantic analysis without full simulation models) as well as on-demand compressed Xilinx Unisim and iCE40 simulation models (`primitive_model`, `primitive_models`) for simulation.
- **MIG IP configurations:** Supplies embedded Xilinx MIG `.prj` configuration files per Artix-7 board (`mig_project`).

## Key Modules

- `src/lib.rs` — `ComponentLibrary`, `Component`, `Template`, `list_templates`, `create_project`, primitive stub/model loaders, and `mig_project`.
- `src/catalog.rs` — Structured `LibraryComponent` catalog representation and dependency inspection.
- `build.rs` — Build-time packaging of project templates and gzip-compressed Xilinx primitive models into `OUT_DIR`.
- `library/` — Embedded components, project templates, MIG `.prj` files, and primitive Verilog stubs/models.

## Workspace Role

Depends on `alchitry_boards` and `lucid_syntax`. Consumed by `alchitry_project`, `alchitry_build`, `alchitry_lsp`, `alchitry_cli`, and `alchitry_gui` to resolve library references, create projects, browse components, and supply FPGA primitives.
