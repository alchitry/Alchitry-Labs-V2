# acf_syntax

Lossless lexer, parser, typed AST, and formatter for Alchitry Constraint Files (`.acf`).

## Responsibilities

- **Lexing:** Tokenizes `.acf` source text using `logos`, preserving trivia (whitespace and comments) alongside keywords, identifiers, pin names, and punctuation.
- **Error-recovering parsing:** Builds a lossless concrete syntax tree (`rowan::GreenNode`) via an event-driven parser that recovers from syntax errors and collects `SyntaxError` spans.
- **Typed AST:** Provides strongly typed AST wrappers over `rowan` syntax nodes (`ast::SourceFile`, constraint items, attributes, native blocks, etc.) for downstream semantic checking and IDE features.
- **Formatting:** Formats `.acf` files consistently directly from the lossless syntax tree while preserving comments.

## Key Modules

- `src/lexer.rs` — Token definitions and `lex()`.
- `src/syntax_kind.rs` — `SyntaxKind` tokens/nodes and `AcfLanguage` (`rowan::Language`).
- `src/parser.rs` — Event-based recursive-descent parser with error recovery.
- `src/ast.rs` — Typed `AstNode` wrappers over the concrete syntax tree.
- `src/format.rs` — Source code formatter for `.acf` files.
- `src/error.rs` — `SyntaxError` type.

## Workspace Role

Pure syntax crate with no internal workspace dependencies. Semantic validation of pin names, IO standards, and board coverage lives in `alchitry_constraints`.
