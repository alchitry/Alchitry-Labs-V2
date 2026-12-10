---
sessionId: session-261210-093314-1gxf
---

# Requirements

### Overview & Goals
Refactor the `alchitrycore` Rust workspace to eliminate duplicated logic, decompose oversized monolithic files (1,000–4,000+ lines), eliminate redundant AST re-parsing outside Salsa, and replace stringly-typed cross-crate contracts with explicit types and cohesive module boundaries.

### Scope

#### In Scope
- Compiler & analysis hotspots: `lucid_analysis` (`eval/expr.rs`, `check/stmts.rs`, Salsa-backed symbol queries), `lucid_sv` (`translate.rs`), and `alchitry_constraints` (`check.rs`).
- Project, language, and protocol layer: `alchitry_project` (`lib.rs`, `symbols.rs`, `alp.rs`), `alchitry_lsp` (`lib.rs`), and `alchitry_gui` (`language.rs`, `workspace/shell.rs`).
- Build, simulation, and CLI tooling: `alchitry_build` (`lib.rs`), `alchitry_sim` (`harness.rs`, `sv_bench.rs`), and `alchitry_cli` (`main.rs`).
- Workspace-internal API improvements (typed completion kinds, shared LSP conversions, Salsa symbol queries, shared simulator runner).

#### Out of Scope
- Functional changes to Lucid language semantics, SystemVerilog output semantics, constraint rules, or GUI visual design.
- Rewriting generated parser crates (`lucid_syntax`, `acf_syntax`) or board definition tables (`alchitry_boards`).
- Introducing third-party CLI or async frameworks not already present in `Cargo.lock`.

### Functional Requirements
1. All existing compiler diagnostics, SystemVerilog generation, constraint checks, simulation harnesses, LSP responses, GUI behaviors, and CLI commands must preserve identical observable behavior.
2. Lucid symbol resolution and AST access in `alchitry_project` must reuse Salsa-cached queries rather than re-parsing source strings on every workspace update or query.
3. Completion items, diagnostics, and line/column conversions shared between `alchitry_lsp` and `alchitry_gui` must use a single source of truth without string-matching on `detail` text.
4. Both Lucid-harness simulations and SV-testbench simulations in `alchitry_sim` must share one Verilator/Icarus staging, flag, and execution pipeline.

### Non-Functional Requirements
- **Maintainability**: No core implementation file remains an undifferentiated 1,000–4,000-line monolith; each module has a single clear responsibility.
- **Dependency Hygiene**: `lsp-types` stays optional on `alchitry_project` (`lsp` feature) so compiler/library consumers remain decoupled from LSP protocol structs.
- **Verification**: Full `cargo test --workspace` and `cargo clippy --workspace --all-targets` pass after the refactoring.

# Technical Design

### Current Implementation
Investigation across the 53k-line workspace identified several structural hotspots:
- **`crates/lucid_sv/src/translate.rs` (4,016 lines)**: Combines global package lowering, module lowering, expression/statement/instance translation, and `ModuleTranslator` (30+ mixed context and mutable state fields) in one file.
- **`crates/lucid_analysis/src/eval/expr.rs` (1,623 lines) & `crates/lucid_analysis/src/check/stmts.rs`**: Contains a ~260-line binary-operator dispatcher and repeats index/selector width + constant-integer validation across array indices, bit selectors, and assignment targets.
- **`crates/alchitry_constraints/src/check.rs` (1,089 lines)**: Combines pin validation, board/top matching, clock/frequency checks, and repeated integer/value formatting helpers.
- **`crates/alchitry_project/src/symbols.rs` (964 lines), `lib.rs` (1,341 lines), `alp.rs` (833 lines)**: Re-parse Lucid and ACF files directly via `lucid_syntax::parse` and `acf_syntax::parse_acf` on queries instead of reusing `lucid_analysis::parse_file`, and `symbols.rs` duplicates Lucid scope/member resolution already tracked by `lucid_analysis`.
- **Duplicated LSP/GUI Protocol Logic**: `alchitry_project` exposes `WorkspaceCompletion.detail: Option<String>` with magic strings (`"module"`, `"port"`, `"signal"`, `"dff"`, etc.) matched independently in `crates/alchitry_lsp/src/lib.rs` (1,089 lines) and `crates/alchitry_gui/src/language.rs` (1,134 lines), both of which also duplicate `LineIndex`, `TextRange`↔`lsp_types::Range`, and diagnostic conversion.
- **Duplicated Sim & Monolithic Build/CLI/GUI Files**: `crates/alchitry_sim/src/harness.rs` and `sv_bench.rs` duplicate `VERILATOR_WARN_FLAGS`, `posix_path`, Verilator space-free `_src` staging, and Icarus/Verilator command invocation; `crates/alchitry_build/src/lib.rs` (1,073 lines), `crates/alchitry_gui/src/workspace/shell.rs` (1,337 lines), and `crates/alchitry_cli/src/main.rs` (1,336 lines) pack unrelated responsibilities into single files.

### Key Decisions
1. **`lucid_sv` Context & Pass Submodules**: Split `ModuleTranslator` into an immutable `ProjectContext` and a mutable per-module `ModuleState` shared across pass submodules (`globals`, `module`, `types`, `instances`, `stmt`, `expr`) rather than keeping a 30-field state bag or introducing a full SV AST IR. This keeps zero extra allocation/IR overhead while eliminating tangled field ownership.
2. **Salsa-Backed Symbols & Shared `lsp_convert` Adapter**: Move Lucid symbol/reference collection into a Salsa query in `lucid_analysis`, type `WorkspaceCompletion` with a `CompletionKind` enum, and place shared `lsp_types` conversion + `LineIndex` helpers in `alchitry_project::lsp_convert` behind an optional `lsp` feature enabled by `alchitry_lsp` and `alchitry_gui`.
3. **Unified Sim Runner & Split Build Modules**: Extract a shared `sim_runner` module inside `alchitry_sim` used by both `harness.rs` and `sv_bench.rs`, and split `alchitry_build/src/lib.rs` into `stage`, `tools`, and `runner` submodules.

### Proposed Changes
1. **Compiler & Analysis (`lucid_analysis`, `alchitry_constraints`)**:
   - Extract a shared helper for evaluating/validating simple-width constant/dynamic index expressions in `lucid_analysis`, removing duplicated branches across `apply_selection` and `check/stmts.rs`.
   - Break `eval_binary_op` and selection lowering out of `eval/expr.rs` into focused submodules.
   - Add a Salsa-cached Lucid symbol & occurrence query in `lucid_analysis` built on `parse_file`, `project_index`, and `module_types` so `alchitry_project` no longer re-parses or re-resolves Lucid scopes from scratch.
   - Split `alchitry_constraints/src/check.rs` into pin resolution, attribute/clock checks, and shared diagnostic/integer-parsing helpers.
2. **SystemVerilog Lowering (`lucid_sv`)**:
   - Separate `ProjectContext` (db, project, module/global name tables, struct layouts, `TranslateOptions`) from `ModuleState` (current module facts, emitted declarations, `always` block buffers, diagnostics, local symbol maps).
   - Move lowering passes into focused submodules with small helper functions for repeated width/range/diagnostic emission.
3. **Project Workspace & Protocol Adapter (`alchitry_project`)**:
   - Replace direct `lucid_syntax::parse` calls in `symbols.rs`, `lib.rs`, and `alp.rs` with `lucid_analysis::parse_file` and the new Salsa symbol query; cache parsed ACF trees per file in `Workspace` (invalidated on `set_file`).
   - Keep SV, ACF, and top-module symbol linking in `alchitry_project/src/symbols.rs` on top of `lucid_analysis` Lucid symbols.
   - Split `alchitry_project/src/lib.rs` by responsibility (`workspace`, `completion`, `hover`, `diagnostics`) and add `lsp_convert` under `#[cfg(feature = "lsp")]`.
4. **Build & Simulation Tooling (`alchitry_build`, `alchitry_sim`)**:
   - Isolate staging, tool resolution, and build runner execution in `alchitry_build`.
   - Consolidate Verilator `_src` space-free copying, `VERILATOR_WARN_FLAGS`, `posix_path`, and Icarus/Verilator compile-and-run orchestration into `alchitry_sim/src/sim_runner.rs`, leaving `harness.rs` and `sv_bench.rs` focused only on testbench generation and waveform/result handling.
5. **Editor, GUI, and CLI Shells (`alchitry_lsp`, `alchitry_gui`, `alchitry_cli`)**:
   - Rewire `alchitry_lsp` and `alchitry_gui/src/language.rs` to use `alchitry_project::lsp_convert` and `CompletionKind`, removing duplicated `LineIndex` and stringly-typed completion mapping.
   - Split `alchitry_lsp/src/lib.rs` into server loop, workspace state, request handlers, and diagnostic publishing.
   - Extract titlebar/toolbar, create-project/settings modals, and action dispatch out of `alchitry_gui/src/workspace/shell.rs`.
   - Split `alchitry_cli/src/main.rs` into `cli.rs` and per-command modules, sharing argument parsing (`next_arg_value`) and board/project loading helpers.

### Data Models / Contracts
- **Lucid Symbols (`lucid_analysis::symbols`)**:
  ```rust
  #[salsa::tracked(returns(ref))]
  pub fn project_lucid_symbols(db: &dyn Db, project: Project) -> Vec<LucidSymbolOccurrence>;
  ```
- **Typed Completions (`alchitry_project`)**:
  ```rust
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub enum CompletionKind {
      Module,
      Global,
      Param,
      Port,
      Signal,
      Dff,
      Fsm,
      FsmState,
      Constant,
      Struct,
      StructMember,
      Enum,
      EnumMember,
      Keyword,
  }

  pub struct WorkspaceCompletion {
      pub label: String,
      pub kind: CompletionKind,
      pub detail: Option<String>,
      pub insert_text: Option<String>,
  }
  ```
- **Shared LSP Conversion (`alchitry_project::lsp_convert`, `feature = "lsp"`)**:
  ```rust
  pub struct LineIndex { /* line start offsets */ }
  pub fn to_lsp_range(index: &LineIndex, range: TextRange) -> lsp_types::Range;
  pub fn from_lsp_range(index: &LineIndex, range: lsp_types::Range) -> Option<TextRange>;
  pub fn to_lsp_diagnostic(index: &LineIndex, diag: &WorkspaceDiagnostic) -> lsp_types::Diagnostic;
  pub fn to_lsp_completion(item: &WorkspaceCompletion) -> lsp_types::CompletionItem;
  ```
- **SV Translator State (`lucid_sv::translate`)**:
  ```rust
  pub(super) struct ProjectContext<'a> {
      pub db: &'a dyn Db,
      pub project: Project,
      pub module_names: HashMap<String, String>,
      pub global_names: HashSet<String>,
      pub struct_layouts: HashMap<StructId, StructType>,
      pub options: &'a TranslateOptions,
  }

  pub(super) struct ModuleState { /* per-module facts, maps, emitted SV sections, diagnostics */ }
  ```
- **Simulator Runner (`alchitry_sim::sim_runner`)**:
  ```rust
  pub(crate) enum SimBackend { Verilator, Icarus }
  pub(crate) fn stage_space_free_sources(files: &[PathBuf], stage_dir: &Path) -> Result<Vec<PathBuf>, SimError>;
  pub(crate) fn compile_and_run_sim(backend: SimBackend, config: &SimCompileConfig) -> Result<SimRunOutput, SimError>;
  ```

### File Structure
- `crates/lucid_analysis/src/`:
  - `eval/expr.rs` -> `eval/mod.rs`, `eval/binary.rs`, `eval/select.rs`, `eval/expr.rs`
  - Add `symbols.rs` (exported via `lib.rs`)
- `crates/alchitry_constraints/src/`:
  - `check.rs` -> `check/mod.rs`, `check/pin.rs`, `check/attrs.rs`
- `crates/lucid_sv/src/`:
  - `translate.rs` -> `translate/{mod,globals,module,types,instances,stmt,expr}.rs`
- `crates/alchitry_project/src/`:
  - `lib.rs` -> `lib.rs`, `workspace.rs`, `completion.rs`, `hover.rs`, `diagnostics.rs`, `lsp_convert.rs` (feature `"lsp"`), `symbols.rs`, `alp.rs`
- `crates/alchitry_build/src/`:
  - `lib.rs` -> `lib.rs`, `stage.rs`, `tools.rs`, `runner.rs`
- `crates/alchitry_sim/src/`:
  - Add `sim_runner.rs`; simplify `harness.rs` and `sv_bench.rs`
- `crates/alchitry_lsp/src/`:
  - `lib.rs` -> `lib.rs`, `server.rs`, `state.rs`, `handlers.rs`, `diagnostics.rs`
- `crates/alchitry_gui/src/`:
  - Simplify `language.rs`; split `workspace/shell.rs` into `workspace/{shell,toolbar,dialogs,actions}.rs`
- `crates/alchitry_cli/src/`:
  - `main.rs` -> `main.rs`, `cli.rs`, `commands/{mod,build,sim,check,toolchain,project}.rs`

### Architecture Diagram
```mermaid
graph LR
  LA[lucid_analysis Salsa + Eval + Symbols] --> LSV[lucid_sv Context + Pass Submodules]
  LA --> AP[alchitry_project Workspace + CompletionKind]
  AP --> CONV[alchitry_project::lsp_convert]
  CONV --> LSP[alchitry_lsp Submodules]
  CONV --> GUI[alchitry_gui Shell + Language]
  AB[alchitry_build stage/tools/runner] --> SIM[alchitry_sim sim_runner]
  SIM --> H[harness.rs]
  SIM --> SVB[sv_bench.rs]
  AP --> CLI[alchitry_cli commands]
  AB --> CLI
  SIM --> CLI
```

### Risks
- **Salsa Query Parity for Symbols**: Moving Lucid symbol resolution into `lucid_analysis` could subtly change edge cases (e.g., `IpStub` vs `External` modules, repeat-loop variables, or global namespaces). Mitigation: keep existing `alchitry_project` symbol/hover/goto-definition tests as the regression oracle and compare symbol sets before deleting old traversal paths.
- **LSP/GUI Offset Semantics**: `alchitry_lsp` and `alchitry_gui` may have minor UTF-16 vs UTF-8 column edge differences in `LineIndex`. Mitigation: audit both implementations line-by-line before unifying into `lsp_convert` and cover multibyte/CRLF positions in unit tests.
- **Verilator Windows/MSYS Path Handling**: `sv_bench.rs` and `harness.rs` may handle slightly different path normalization edge cases when copying into `_src`. Mitigation: preserve `posix_path` and space-free staging semantics inside `sim_runner.rs` and verify existing simulation tests.

# Testing

### Validation Approach
Every refactoring stage preserves existing external behavior and is validated incrementally with targeted crate test suites, followed by a full workspace check:
- Targeted per-crate unit & integration tests after each stage (`cargo test -p <crate>`).
- Feature-matrix check for `alchitry_project` (`cargo check -p alchitry_project` without `lsp`, and `cargo test -p alchitry_project --features lsp`).
- Full workspace build, test, and lint verification (`cargo test --workspace` and `cargo clippy --workspace --all-targets`) at completion.

### Key Scenarios
1. **Lucid Analysis & Constraints**: Expression evaluation (binary ops, bit/array selection, dynamic selectors), statement checking, and ACF constraint validation produce identical diagnostics and widths.
2. **SystemVerilog Lowering**: `lucid_sv` produces identical SV files and `T0001` diagnostics across globals, structs, enums, module instances, and `always` blocks.
3. **Salsa Caching & Project Symbols**: Editing a file in `alchitry_project::Workspace` updates Lucid symbols, hover, go-to-definition, and completions without re-parsing untouched files, and `CompletionKind` maps cleanly to both LSP `CompletionItemKind` and GUI badges.
4. **LSP & GUI Conversion Parity**: `LineIndex` round-trips UTF-8/UTF-16 positions, multiline spans, and diagnostics identically in `alchitry_lsp` and `alchitry_gui`.
5. **Build & Simulation Runners**: Both `harness.rs` and `sv_bench.rs` stage sources, invoke Icarus/Verilator via `sim_runner`, and report compile/runtime diagnostics cleanly.
6. **CLI Commands**: All `alchitry` subcommands (`build`, `sim`, `check`, `toolchain`, `new`/`open`, `lsp`) parse flags and return identical exit codes and error messages.

### Edge Cases
- Spaces in project paths during Verilator staging (`stage_space_free_sources` / `posix_path`).
- CRLF line endings and non-ASCII UTF-16 surrogate pairs in `lsp_convert::LineIndex`.
- `IpStub` / external SystemVerilog modules vs regular Lucid modules during symbol collection and completion filtering.
- Poisoned / unknown-width expressions in `eval/select.rs` and `check/stmts.rs` avoiding cascading diagnostics.

### Test Changes
- Add unit tests in `crates/alchitry_project/src/lsp_convert.rs` covering `LineIndex` ASCII, multibyte UTF-16, and CRLF range conversions as well as `CompletionKind` mapping.
- Add unit tests in `crates/lucid_analysis/src/symbols.rs` verifying Salsa symbol extraction parity with `alchitry_project` symbol tests.
- Add unit tests in `crates/alchitry_cli/src/cli.rs` covering `next_arg_value` and subcommand flag parsing if not already covered.

# Delivery Steps

### ✓ Step 1: Modularize lucid_analysis and alchitry_constraints and add Salsa symbol queries
Index-selection checks, expression evaluation, constraint checks, and Lucid symbol indexing live in focused, non-duplicated modules backed by Salsa queries.

- Split `crates/lucid_analysis/src/eval/expr.rs` into `eval/mod.rs`, `eval/binary.rs`, and `eval/select.rs`, extracting a shared bit/array index-evaluation helper reused by both `eval/select.rs` and `crates/lucid_analysis/src/check/stmts.rs`.
- Add `crates/lucid_analysis/src/symbols.rs` with a Salsa-cached Lucid symbol & occurrence query using `parse_file`, `project_index`, and `module_types`, and export it from `crates/lucid_analysis/src/lib.rs`.
- Split `crates/alchitry_constraints/src/check.rs` into `check/mod.rs`, `check/pin.rs`, and `check/attrs.rs`, consolidating integer/width parsing and diagnostic helper functions.
- Run `cargo test -p lucid_analysis -p alchitry_constraints` to confirm zero behavioral regressions.

### ✓ Step 2: Decompose lucid_sv/src/translate.rs into Context & Pass submodules
`lucid_sv`'s 4,016-line SystemVerilog translator is split into focused pass submodules with explicit immutable context and mutable module state.

- Separate `ModuleTranslator`'s 30+ fields into an immutable `ProjectContext` and a mutable per-module `ModuleState`.
- Split `crates/lucid_sv/src/translate.rs` into `translate/mod.rs`, `translate/globals.rs`, `translate/module.rs`, `translate/types.rs`, `translate/instances.rs`, `translate/stmt.rs`, and `translate/expr.rs`.
- Extract shared SV expression/width formatting and unsupported-construct diagnostic helpers to remove repeated emission logic.
- Run `cargo test -p lucid_sv` to verify identical generated SystemVerilog and diagnostics.

### ✓ Step 3: Refactor alchitry_project caching, symbols, CompletionKind, and shared LSP conversions
`alchitry_project` reuses Salsa-cached parses and symbols, exposes typed completion kinds, and provides shared LSP conversion helpers.

- Replace direct `lucid_syntax::parse` calls in `crates/alchitry_project/src/symbols.rs`, `lib.rs`, and `alp.rs` with `lucid_analysis::parse_file` and the new Salsa symbol query, and cache ACF parses per file in `Workspace`.
- Replace stringly-typed `WorkspaceCompletion.detail` matching with a typed `CompletionKind` enum on `WorkspaceCompletion`.
- Split `crates/alchitry_project/src/lib.rs` into `workspace.rs`, `completion.rs`, `hover.rs`, and `diagnostics.rs`.
- Add an optional `lsp` feature (`lsp-types`) and `crates/alchitry_project/src/lsp_convert.rs` containing shared `LineIndex`, range, diagnostic, and completion conversion helpers.
- Run `cargo test -p alchitry_project` (with and without `--features lsp`).

### ✓ Step 4: Split alchitry_build and unify alchitry_sim runner infrastructure
`alchitry_build` and `alchitry_sim` separate build staging, tool discovery, and simulator execution without duplicating Verilator/Icarus runner code.

- Split `crates/alchitry_build/src/lib.rs` into `stage.rs`, `tools.rs`, and `runner.rs` to isolate project staging, tool lookup, and process execution.
- Extract `crates/alchitry_sim/src/sim_runner.rs` to own Verilator space-free `_src` staging, `VERILATOR_WARN_FLAGS`, `posix_path`, and shared Icarus/Verilator compile-and-run execution.
- Refactor `crates/alchitry_sim/src/harness.rs` and `crates/alchitry_sim/src/sv_bench.rs` to delegate tool execution and source staging to `sim_runner.rs`.
- Run `cargo test -p alchitry_build -p alchitry_sim` to verify simulation and build workflows.

### ✓ Step 5: Modularize alchitry_lsp, alchitry_gui, and alchitry_cli around shared adapters
`alchitry_lsp`, `alchitry_gui`, and `alchitry_cli` delegate protocol conversions to `alchitry_project::lsp_convert` and split monolithic entry/UI files into cohesive submodules.

- Enable `alchitry_project`'s `lsp` feature in `alchitry_lsp` and `alchitry_gui`, deleting duplicated `LineIndex`/range/diagnostic/completion converters in `crates/alchitry_lsp/src/lib.rs` and `crates/alchitry_gui/src/language.rs`.
- Split `crates/alchitry_lsp/src/lib.rs` into `server.rs`, `state.rs`, `handlers.rs`, and `diagnostics.rs`.
- Split `crates/alchitry_gui/src/workspace/shell.rs` by extracting titlebar/toolbar, create-project/settings modals, and action handlers into dedicated submodules under `crates/alchitry_gui/src/workspace/`.
- Split `crates/alchitry_cli/src/main.rs` into `cli.rs` and `commands/{build,sim,check,toolchain,project}.rs`, consolidating repeated argument-parsing (`next_arg_value`) and workspace-loading helpers.
- Run `cargo test --workspace` and `cargo clippy --workspace --all-targets`.