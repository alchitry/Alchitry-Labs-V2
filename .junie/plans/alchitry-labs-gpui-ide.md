---
sessionId: session-261209-094048-1nt7
---

# Requirements

### Goal
Create a standalone `gpui-kit` desktop IDE for step 11 of `.junie/goals.md`, visually modeled on [Alchitry Labs V2](https://github.com/alchitry/Alchitry-Labs-V2).

### Scope
- Provide the familiar project tree, editor, toolbar/menu, status, and output areas; make areas resizable and tabs draggable, with horizontal and vertical editor splits.
- Open V2 JSON `.alp` projects; create projects from bundled templates with a name, destination, and compatible board; save a project as a separate copy.
- Create and register Lucid, SystemVerilog, ACF, and Python testbench files.
- Offer normal editing, save, undo/redo, syntax highlighting, completion, Ctrl-click definition, and hover messages, including live diagnostics. The GUI uses Rust APIs directly rather than the LSP; keep the LSP current with applicable new editor features for external clients.
- Build projects and run Python testbenches or SystemVerilog benches with textual output and status; keep the UI responsive and allow cancellation.
- Protect unsaved work on closing, switching projects, copying, or running jobs; report validation, filesystem, toolchain, and simulation errors visibly.

### Cross-platform requirement
The GUI must build, launch, and provide its project, editing, and job workflows on Linux, Windows, and macOS. Use platform-appropriate paths, dialogs, and keyboard shortcuts; missing or unsupported external tools must produce actionable errors without preventing editing.

### Boundaries
No waveform viewer, board programming, debugging, interactive virtual board, or full Labs V2 feature parity. Build and simulation remain subject to the existing external toolchain requirements.

# Technical Design

### Current implementation
- `alchitry_project::Workspace` loads V2 `.alp` files, accepts unsaved text via `upsert_file`, and provides diagnostics and definitions using `FileId` and byte-based `TextSize` ranges; `alp.rs` reads disk, component, string-file, and IP references but does not provide project editing.
- `alchitry_build::build` accepts a mutable workspace, cancellation flag, and output callback. `alchitry_lsp/src/lib.rs` supplies full-document synchronization, definition, diagnostics, project information, and build requests, but not completion or hover; `editors/vscode/src/extension.ts` demonstrates tree grouping and build notifications.
- `alchitry_library/library/projects` contains `.alp` templates and associated assets, but `ComponentLibrary` currently embeds only `library/components`. `alchitry_cli/src/sim.rs` orchestrates `alchitry_sim` staging, Python tests, and SV benches.
- `.github/workflows/ci.yml` already runs workspace tests on Linux x64/ARM64, Windows x64, and macOS ARM64. `alchitry_toolchain::Platform` supports these same bundled toolchain platforms; GUI availability must not depend on bundled-tool support.

### Key decisions
- The GUI calls shared Rust workspace, project, build, and simulation APIs directly; it does not launch, connect to, or depend on an LSP server. Put reusable language logic in `alchitry_project` and keep `alchitry_lsp` up to date with applicable new editor features so external clients benefit too.
- Use `gpui-kit` dock and editor facilities where supported; adapt or extend them for Alchitry languages rather than inventing a separate GUI framework. Pin compatible dependencies and verify editor, dock, windowing, and native dependency support on Linux, Windows, and macOS early; resolve platform gaps rather than silently dropping a platform. Reference the Labs V2 UI for colors, spacing, controls, and default layout.
- Use portable filesystem, process, and dialog APIs, with platform-specific adapters only where necessary. Respect Windows drive/UNC paths and case behavior, Unix paths, native shortcut modifiers, executable naming, and process cancellation; keep unavailable or unsupported external toolchains separate from basic GUI operation.
- One document model per file identity owns text, dirty state, and revision across all split views; each view owns its selection and scroll position. A background analysis controller serializes access to its mutable `Workspace`, feeds it open-document changes, and returns revision-tagged results. Discard results from an old document, workspace revision, or project generation; map editor positions to workspace byte offsets correctly.
- Jobs run off the UI thread against saved project contents using a separate workspace, so a build or simulation cannot block live editor analysis. Prompt to save or cancel before build/simulation, Save As, project switch, or closing dirty documents; surface job output, final status, cancellation, and errors without silently discarding edits.

### Contracts and behavior
- Add a library template catalog and materializer, conceptually `list_templates() -> Result<Vec<Template>, Error>` and `create_project(template_id, name, board, destination) -> Result<PathBuf, Error>`. Read template metadata and board compatibility from bundled `.alp` files; package referenced template assets while excluding caches and generated outputs. Preserve component references, update project identity/board, and avoid partial or overwritten destinations on failure.
- Add project operations for saving a copy and registering new files. Preserve unknown JSON fields, project structure, top selection, test/constraint roles, IP metadata, and virtual/component references. Copy project-local disk assets; rebase external disk references so they still resolve without modifying the originals. Reject collisions, invalid names, self-copy and unsafe paths; use staged or rollback-safe writes.
- Add shared completion and symbol-hover APIs to `Workspace` using its syntax/symbol indexes; call them directly from the GUI alongside `diagnostics` and `definition`, and show diagnostic hover from workspace diagnostics. Cover Lucid symbols/keywords and applicable SV/ACF contexts, returning no misleading result when unsupported. Adapt `alchitry_lsp` to expose those shared results through standard completion and hover capabilities, and update it for future applicable editor features rather than duplicating analysis.
- Support highlighting for Lucid, SystemVerilog/Verilog, ACF, and Python using compatible editor grammars or adapters based on existing syntax definitions; ensure Lucid and ACF highlighting are actually available rather than assuming toolkit support. Map workspace component identities to read-only GUI documents using the existing component library.
- Load a separate workspace from the saved project for each job and invoke `alchitry_build::build` directly, forwarding its output callback and cancellation flag. Extract reusable simulation orchestration from the CLI into `alchitry_sim` without changing CLI behavior; return structured `TestReport`/summary events and stream available output, with cancellation and actionable missing-tool errors. Refresh the tree and analysis workspace after project changes, reapplying open unsaved buffers and remapping file identities if needed.

### File structure
- Add `crates/alchitry_gui/` for the GPUI binary, dock panels, document model, direct workspace analysis controller, project dialogs, and job/output controllers; register dependencies in workspace manifests.
- Extend `crates/alchitry_library/src/lib.rs` and bundled project assets for template access; add project mutation services under `crates/alchitry_project/src/`.
- Extend `crates/alchitry_project/src/symbols.rs` and `crates/alchitry_lsp/src/lib.rs` for completion and hover; reuse `editors/vscode/syntaxes/` and syntax crates as language references.
- Reuse `crates/alchitry_build/src/lib.rs` directly; extend `crates/alchitry_sim/src/` and adapt `crates/alchitry_cli/src/sim.rs` to share simulation orchestration.
- Extend `.github/workflows/ci.yml` with GUI build and platform-suitable automated checks on Linux, Windows, and macOS, using the existing platform matrix where practical.

### Architecture
```mermaid
graph LR
 GUI[GPUI IDE] --> Documents[Shared documents]
 Documents --> Analysis[Analysis controller]
 Analysis --> Workspace[Shared workspace APIs]
 GUI --> Projects[Project services]
 Projects --> Files[Project files and templates]
 GUI --> Jobs[Build and simulation jobs]
 Jobs --> Workspace
 Jobs --> Tools[External tools]
 External[External editor] --> LSP[Alchitry LSP]
 LSP --> Workspace
```

### Risks
`gpui-kit` integration, Lucid/ACF highlighting, native dependencies on all three operating systems, and the precise Labs V2 appearance need early verification. The existing bundled OSS CAD toolchain supports Windows x64, Linux x64/ARM64, and macOS ARM64; report unavailable tools clearly on other hosts without implying that the GUI itself is unsupported. Template or Save As references may contain external paths or IP assets; test actual templates and never overwrite or silently drop data. Coordinate workspace reloads and open documents so project changes do not replace unsaved buffers; serialize mutable analysis state, reject stale results, and keep build preparation and process cancellation responsive.

# Testing

### Validation
- Add Rust tests for template metadata, board compatibility, materialization, JSON round-tripping, new-file registration, Save As references and rollback/collision behavior using temporary directories and existing `.alp` fixtures.
- Extend `alchitry_project/tests/symbols.rs` and `alchitry_lsp/tests/server.rs` for shared completion and hover, diagnostics, definitions, unsaved edits, UTF-16 positions, component URIs, and project reloads; use the existing in-memory LSP connection pattern and compare applicable GUI and LSP results.
- Add headless document/analysis-controller tests and toolkit-supported UI integration tests for shared split buffers, Unicode byte-offset mapping, stale cross-file results, reloads with unsaved overlays, drag/split layout, dirty prompts, project refresh, and error states.
- Cover simulation orchestration and GUI job lifecycle with fake tools or existing test fixtures: output, success, failure, missing tools, cancellation, and no UI-thread blocking. Preserve CLI regression coverage.
- Build and run platform-suitable automated tests natively on Linux, Windows, and macOS in CI; exercise platform-specific path handling, shortcuts, tool discovery, and cancellation. Use real desktop sessions or platform-capable UI automation for launch, project open/edit/save, and job/error smoke tests on each OS; cross-compilation alone is not evidence the GUI works.
- Run targeted crate tests and workspace checks; where a desktop session, platform runner, or proprietary tools are unavailable, record the unverified cases and use deterministic fixtures where appropriate instead of claiming platform or hardware/tool runs.

# Delivery Steps

### ✓ Step 1: Add template and project mutation services
Bundled templates and safe project operations are available through reusable Rust APIs.

- Expose template metadata and materialization from `alchitry_library`, including compatible board selection and required assets.
- Add `.alp`-preserving create-file and Save As operations to `alchitry_project`, with collision checks, external-reference rebasing, and rollback-safe writes.
- Test real template fixtures, project round trips, IP/component references, invalid destinations, failure cleanup, and OS-specific paths.

### ✓ Step 2: Build the docked desktop shell and project workflows
A `gpui-kit` application opens and creates projects in a Labs V2-style workspace.

- Add the `alchitry_gui` binary, theme, menus, project tree, docked panels, and status/output areas using Labs V2 and the VS Code tree as references.
- Verify GPUI, dock/editor facilities, and native dependencies support Linux, Windows, and macOS; implement platform-appropriate windowing, dialogs, and keyboard modifiers.
- Add native GUI build and suitable automated checks for all three OSes to the existing CI matrix; smoke-test GUI launch and project workflows on each platform where desktop sessions are available.
- Implement draggable tabs, resizable docks, nested horizontal and vertical editor splits, and project open/create dialogs.
- Connect the template catalog and project information to the UI; test project selection, creation, and layout behavior.

### ✓ Step 3: Implement shared editor and language features
Split editor views provide synchronized editing and Alchitry-aware language assistance.

- Implement shared document state, file saving, dirty prompts, highlighting, and a background controller that feeds open buffers directly to `Workspace` and handles project changes.
- Extend workspace analysis with completion and hover; integrate diagnostics, Ctrl-click definition, and read-only component documents directly into the GUI. Update the LSP handlers to expose the same applicable shared editor features to external clients.
- Test split synchronization, Unicode offsets, unsaved edits, stale workspace results, GUI/LSP feature parity, and diagnostic refresh.

### ✓ Step 4: Connect project copy and file creation dialogs
Users can safely copy projects and add source, constraint, and test files from the IDE.

- Bind Save As and new Lucid, SystemVerilog, ACF, and Python testbench actions to the project services.
- Refresh the project tree and GUI analysis workspace after mutations, reapply unsaved document overlays, and protect open-document state.
- Test dialog validation, collisions, copy independence, role registration, and project-switch/close prompts.

### ✓ Step 5: Connect asynchronous build and simulation jobs
Builds and simulations run with cancellable background execution and textual results.

- Call `alchitry_build::build` with a separate saved-project workspace, forwarding output and cancellation; extract shared Python/SV simulation orchestration from the CLI into `alchitry_sim`.
- Add save-before-run checks, output/status presentation, cross-platform process cancellation, and clear missing or unsupported toolchain and execution errors without blocking editing.
- Test job events and cancellation with fixtures or fake tools, preserve CLI behavior, and run targeted checks plus workspace validation.