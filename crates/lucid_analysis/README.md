# lucid_analysis

Incremental semantic analyzer, constant evaluator, elaborator, and IDE intelligence engine for Lucid HDL projects, built on `salsa`.

## Responsibilities

- **Incremental query database:** Defines the `salsa` database (`AnalysisDatabase`, `Project`, `SourceFile`, `ExternalModule`) so parsing, indexing, type checking, and diagnostics recompute incrementally as files change.
- **Project indexing & scoping:** Indexes Lucid modules, globals, enums, structs, and external (SystemVerilog/IP/primitive) module declarations across a project (`project_index`, `global_scope`, `Scope`).
- **Constant & width evaluation:** Evaluates compile-time bit values, signed/unsigned arithmetic, built-in Lucid functions, bit selections, and parameterized signal widths (`eval`, `value`).
- **Type & semantic checking:** Validates declarations, flip-flops (`dff`), module instantiations, parameter constraints, always-block control flow, signal widths/types, and driver/read-write checks (`check`, `drivers`).
- **Elaboration & interfaces:** Elaborates the module instance hierarchy from a top module (`elaborate`), resolves module signatures and concrete port/parameter interfaces (`module_signature`, `module_interface`, `top_interface`, `target_interface`).
- **IDE queries:** Produces symbol occurrences for go-to-definition/references/rename (`project_lucid_symbols`), context-aware completions (`lucid_completions`), and diagnostics (`file_diagnostics`, `project_diagnostics`) with stable diagnostic codes (`codes`).

## Key Modules

- `src/db.rs` — `salsa` database inputs, tracked structures, and `AnalysisDatabase`.
- `src/index.rs`, `src/global.rs`, `src/scope.rs`, `src/names.rs` — Symbol indexing, global scopes, and name resolution.
- `src/signature.rs`, `src/top_interface.rs`, `src/target.rs` — Module signatures, resolved port/param interfaces, and top/simulation target interfaces.
- `src/value/` — Bit-vector values, operations, and width/struct type representation.
- `src/eval/` — Compile-time expression, binary op, built-in function, and bit-selection evaluation.
- `src/check/` — Semantic checking for declarations, DFFs, instances, and statements.
- `src/drivers.rs` — Signal driver and assignment flow checks.
- `src/elaborate.rs` — Parameterized design hierarchy elaboration.
- `src/symbols.rs`, `src/completion.rs`, `src/diag.rs`, `src/codes.rs` — Symbols, completions, and diagnostic reporting.

## Language Semantics Notes

- **Shift signedness:** All four shift operators (`<<`, `>>`, `<<<`, `>>>`) follow SystemVerilog (IEEE 1800 §11.8.1) signedness rules and preserve the signedness of their left-hand operand. Logical right shift (`>>`) still zero-fills vacated MSBs, while arithmetic right shift (`>>>`) sign-extends MSBs when the left-hand operand is signed (and zero-fills when unsigned).

## Workspace Role

Depends on `lucid_syntax` and `alchitry_diagnostics`. Consumed by `lucid_sv` for translation, `alchitry_project` for workspace-level IDE features, and `alchitry_build`/`alchitry_sim` for checked interfaces.
