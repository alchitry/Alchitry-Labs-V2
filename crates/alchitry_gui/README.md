# alchitry_gui

Desktop IDE application (binary name: `alchitry-labs`) for Alchitry Labs V2, built on GPUI (`gpui-kit` / `gpui-base`).

## Responsibilities

- **Application shell & docking workspace (`workspace`):** Manages the main desktop window, dockable panel layout, toolbar, status bar, board selector, keyboard shortcuts, and end-to-end user workflows (open/save/build/load/simulate).
- **Code editor & language integration (`panels/editor`, `language`, `ui/editor`):** Provides syntax highlighting, bracket matching, code folding, formatting, diagnostics squiggles, hover popovers, completions, minimap, and `alchitry_lsp::lsp_convert`-backed navigation for Lucid, SystemVerilog, ACF, and Python testbenches.
- **IDE panels (`panels`):**
  - `project` & `project_summary` — Project file tree, IP core syncing, timing/utilization summaries.
  - `output` — Streaming build, simulation, and loader logs.
  - `simulation` — Waveform viewer canvas built on `alchitry_waveform` (`ui/waveform_graph`) and test run controls.
  - `board_simulation` — Interactive visual simulation of Alchitry boards and Io elements using bundled SVG board graphics (`assets/boards/`).
  - `serial_terminal` — Live UART serial terminal connected to hardware via `alchitry_interface`.
  - `register_interface` — Interactive register read/write UI and live value graphing backed by `alchitry_interface::register_interface`.
- **Modal windows & dialogs (`windows`, `ui/dialog`):** New project wizard (from `alchitry_library` templates), new file dialog, component library browser, settings window (including project-level Vivado bitstream XDC settings saved in `.alp`), and stale-build/confirmation dialogs.
- **Background services (`services`):** Asynchronous analysis, document buffers, project state, settings persistence/validation/JSON schema, managed toolchain installation/status, and background job runners for builds, Vivado IP cores, board programming/loading, and simulations.
- **Reusable UI components & theme (`ui`, `theme.rs`):** Custom widgets (cards, tree view, dock skin, animated visibility, smooth scrolling, SVG rendering, drag-reorder, multi-slider) and IDE theming, backed by an in-crate UI test suite (`ui_tests`).

## Key Modules

- `src/main.rs` — Application entry point; warms the component catalog and starts `workspace::run()`.
- `src/workspace/` — Top-level shell, shared state, actions, shortcuts, toolbar, status bar, and workflows.
- `src/panels/` — Dockable feature panels (editor, project tree, summary, output, waveform sim, board sim, serial terminal, register interface).
- `src/windows/` — Standalone windows (new project, new file, component library, settings).
- `src/services/` — Background analysis, documents, project management, settings, toolchain management, and async jobs.
- `src/language/` — Editor syntax highlighting, bracket matching, folding, and workspace language bridge.
- `src/ui/`, `src/theme.rs`, `assets/` — Custom GPUI widgets, theme definitions, and embedded SVG icons/board artwork.

## Workspace Role

Top-level desktop GUI binary composing the workspace stack (`acf_syntax`, `lucid_syntax`, `alchitry_boards`, `alchitry_diagnostics`, `alchitry_interface`, `alchitry_library`, `alchitry_lsp`, `alchitry_project`, `alchitry_python`, `alchitry_toolchain`, `alchitry_build`, `alchitry_sim`, and `alchitry_waveform`).
