# alchitry_diagnostics

Shared diagnostic types, source line/column indexing, and text rendering primitives used across the Alchitry Labs workspace.

## Responsibilities

- **Unified diagnostic model:** Defines `Diagnostic`, `Severity` (`Error`, `Warning`, `Info`), `Origin` (`LucidSyntax`, `LucidSemantic`, `SystemVerilog`, `Constraint`, `Project`, `Translator`), `Label`, and `FileId` so every frontend and tool reports errors in one consistent representation.
- **Deterministic ordering and deduplication:** Provides `sort_and_dedup` to sort diagnostics by file path, byte offset, severity, and error code, and remove exact duplicates.
- **Line/column mapping:** Implements `LineIndex` to convert `text_size` byte offsets and ranges into line/column positions for CLI output, editor markers, and LSP coordinates.
- **Human-readable rendering:** Offers `render_short` (single-line compiler-style format) and `render_rich` (multi-line source excerpts with underlined spans, secondary labels, and notes).

## Key Modules

- `src/lib.rs` — Core diagnostic structs/enums (`Diagnostic`, `FileId`, `Severity`, `Origin`, `Label`) and `sort_and_dedup`.
- `src/line_index.rs` — Byte-offset to line/column conversion (`LineIndex`).
- `src/render.rs` — Short and rich diagnostic formatters (`render_short`, `render_rich`).

## Workspace Role

This is a leaf foundation crate with no internal workspace dependencies (only `text-size`). Higher-level analysis, constraint, translation, project, CLI, LSP, and GUI crates all depend on it to exchange and display diagnostics.
