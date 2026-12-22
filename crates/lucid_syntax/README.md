# lucid_syntax

Lossless lexer, parser, typed AST, and formatter for the Lucid HDL (`.luc`).

## Responsibilities

- **Lexing:** Tokenizes Lucid source text with `logos`, preserving all whitespace and comments for lossless round-tripping.
- **Error-recovering parsing:** Parses Lucid files (modules, globals, declarations, `always` blocks, statements, expressions, types, and unsupported/testbench recovery cases) into a `rowan` concrete syntax tree and returns `Parse` with collected `SyntaxError`s.
- **Typed AST:** Exposes ergonomic typed AST nodes and operator enums (`ast::SourceFile`, module/global items, statements, expressions, types, unary/binary ops) over the lossless syntax tree.
- **Formatting:** Provides canonical Lucid source formatting (`format`) from the syntax tree.

## Key Modules

- `src/lexer.rs` — Token definitions and `lex()`.
- `src/syntax_kind.rs` — `SyntaxKind` definitions and `LucidLanguage` (`rowan::Language`).
- `src/parser/` — Event-buffered parser, tree sink, and modular grammar (`items`, `always`, `stats`, `expr`, `types`).
- `src/ast/` — Typed AST nodes (`nodes.rs`) and operator definitions (`ops.rs`).
- `src/format.rs` — Lucid source code formatter.
- `src/error.rs` — `SyntaxError` definition.

## Workspace Role

Pure syntax crate with no internal workspace dependencies. Semantic analysis and elaboration are handled by `lucid_analysis`, and SystemVerilog code generation is handled by `lucid_sv`.
