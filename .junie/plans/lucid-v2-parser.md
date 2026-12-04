---
sessionId: session-261204-082050-1kuz
---

# Requirements

### Overview & Goals
This is step 1 of `.ai/goals.md`: a Rust parser for Lucid V2 that accepts exactly the language defined by the current ANTLR grammar ([Lucid.g4](https://raw.githubusercontent.com/alchitry/Alchitry-Labs-V2/refs/heads/master/src/main/kotlin/com/alchitry/labs2/parsers/grammar/Lucid.g4)), **minus the testbench constructs**. Lucid testbenches will be replaced by Python testbenches (goal 5), so `testbench`, `test` and `fun` are not part of the parsed language. It uses `logos` for lexing and `rowan` for a lossless CST. Later steps (the SV translator, LSP, formatter, refactoring and debug-signal routing) will build on it, so it must:
- keep all source text, including comments and whitespace
- tolerate errors
- expose a typed AST

### Scope
**In scope**
- Turn the empty single crate into a Cargo workspace, with `crates/lucid_syntax` (library) and `crates/alchitry_cli` (debug binary).
- A lexer that matches ANTLR token behavior exactly, including the `x{` predicates and the rule that the first-defined token wins when two matches have equal length.
- An event-based recursive-descent parser with a Pratt expression parser, covering every rule in `Lucid.g4` except the testbench-only rules (`testBench`, `testBlock`, `functionBlock`, `functionArg`, `functionBody`).
- The `testbench`, `test` and `fun` keywords stay reserved. Using them gives a clear "not supported, use a Python testbench" error, and the parser skips the construct and keeps going.
- Error recovery, so a single error doesn't stop the rest of the file from being parsed.
- Typed AST wrappers over the CST.
- Tests: the Alchitry Labs `.luc` library as a vendored corpus, CST snapshot tests, lexer tests and robustness tests.
- A debug CLI that prints tokens, the CST and errors for a file.

**Out of scope**
- Semantic analysis: name resolution, width checking, type checking.
- SV translation, the LSP, formatting, incremental reparsing (the design leaves room for it) and a live differential test against the JVM ANTLR parser.
- Lucid testbench syntax: the `testbench` item, `test` blocks and `fun` blocks. There are no tree nodes or AST types for them.
- Rejecting simulation-only `$` functions such as `$tick` or `$assert`. Syntactically they are ordinary function calls; a later semantic pass can reject them.

### User Stories
- As a toolchain developer, I want `lucid_syntax::parse(text)` to return a lossless tree and a list of errors, so the translator and LSP can be built on it.
- As a future LSP user, I want useful errors and a usable tree even while a file is half-written.
- As a maintainer, I want any valid Alchitry Labs library file to parse with no errors, so I can trust that it matches the ANTLR grammar.

### Functional Requirements
- Running `parse(text)` never panics, and `tree.text() == text` for any input.
- Every valid non-testbench program under `Lucid.g4` parses with zero errors. The tree has one node kind per supported grammar rule, with expression alternatives grouped into a few node kinds (see Technical Design).
- A `testbench` item, or a `test`/`fun` block inside a module body, produces one error, `testbenches are not supported; use a Python testbench` (or the `test`/`fun` equivalent), covering the whole construct. The construct is wrapped in an `ERROR` node, and items and statements after it parse normally.
- Matching ANTLR behavior includes:
  - Newlines are significant. `semi` is `NL | NL* ';'`, and `NL*` is allowed wherever the grammar permits it.
  - Operator precedence and associativity follow the ANTLR rules: binary operators are left-associative, while the ternary is right-associative.
  - Lexer quirks are reproduced: `x{` splitting, `head` lexing as HEX, keywords beating identifiers when lengths tie, and REAL allowing a leading `-`.
  - The `caseJunk` construct is accepted, as in ANTLR.
- Each error has a message and a `TextRange`. Invalid input still produces `ERROR` nodes and a tree for the rest of the file.
- The CLI command `alchitry parse <file> [--tokens]` prints the debug tree and errors as `line:col: message`.

### Non-Functional Requirements
- Parsing takes linear time, and there is no backtracking beyond fixed-size lookahead.
- Edition 2024 on stable Rust, with no build-time code generation.
- Library crate dependencies: `logos`, `rowan`, `text-size` (re-exported by rowan). Dev dependency: `insta`.

# Technical Design

### Current Implementation
The repo is an empty crate: `Cargo.toml` (package `AlchitryCore_`, edition 2024, no dependencies) and a hello-world `src/main.rs`. The only reference material is `.ai/goals.md` and the Alchitry Labs V2 sources: the grammar, plus the `.luc` files in `src/main/resources/library/components/**`.

### Key Decisions
- **Cargo workspace** (chosen by you). The root becomes a virtual workspace (`resolver = "3"`, `[workspace.dependencies]`). Future crates (`lucid_sv`, `sv_adapter`, `lsp`) can be added next to `lucid_syntax` with enforced boundaries.
- **Event-based parser, rust-analyzer style** (chosen by you).
  - The parser works on non-trivia tokens and emits `Start{kind}` / `Token` / `Finish` / `Error` events.
  - A `Sink` replays the events into a rowan `GreenNodeBuilder` and inserts whitespace and comment trivia.
  - `Marker::precede` handles left-recursive constructs (binary operators, dup) without backtracking.
- **`NEWLINE` is a real token, not trivia.** Grammar functions call `p.eat_nls()` wherever `NL*` appears, and `semi()` checks for `NL` or `;`. This mirrors the grammar one-to-one and makes it easy to check parity.
- **Lexing in two phases.**
  - Phase 1: logos lexes raw tokens. Identifier-like and number-like words use a single permissive pattern that includes `x`.
  - Phase 2: a fixup pass.
    1. Truncate a word at the first `x` that is directly followed by `{`, and re-lex from that point so `x{` becomes its own token.
    2. Classify the word: keyword → HEX/BIN/DEC (if the whole word matches) → CONST_ID (`[A-Z][A-Z0-9_]*`) → SPACE_ID / TYPE_ID.
  - This reproduces ANTLR's semantic predicates and first-rule-wins ties, which logos can't express directly.
- **Pratt expression parser** with binding powers derived from the order of alternatives in `expr`. Grouped node kinds: `PREFIX_EXPR` and `BIN_EXPR` keep the operator token, and the typed AST maps it to an op enum.
- **Typed AST is hand-written**, using small `ast_node!` / `ast_enum!` macros, with no ungrammar or codegen. This keeps the build simple, and codegen can be added later if the node count grows.
- **Snapshot tests use `insta`** over data-driven `.luc` files.
- **Testbench constructs are excluded, but their keywords stay reserved.**
  - `testbench`, `test` and `fun` are still lexed as keywords, as in ANTLR. That keeps token parity, so `test` is never a valid identifier.
  - The parser recognizes these keywords only so it can report the targeted error and skip the construct as a balanced region.
  - There are no `TEST_BENCH`, `TEST_BLOCK`, `FUNCTION_BLOCK` or `FUNCTION_ARG` node kinds and no AST types. This keeps the CST and AST limited to what the translator and LSP will support.

### Proposed Changes
**Lexer (`lexer.rs`)**
- `pub fn lex(text) -> Vec<Token { kind: SyntaxKind, len: TextSize }>`.
- Covers every literal from the grammar:
  - Keywords: `global module input output inout signed sig dff const enum struct always if else case default repeat`. `testbench`, `fun` and `test` are lexed as reserved keywords only (see Key Decisions).
  - Punctuation: `#( # c{ x{ ( ) [ ] { } < > . , ; : = ~ ! - + * / >> << <<< >>> & ^ | && || == != >= <= ?`.
  - `HEX BIN DEC REAL INT STRING FUNCTION_ID TYPE_ID CONST_ID SPACE_ID NEWLINE`.
  - Trivia: `WHITESPACE COMMENT BLOCK_COMMENT`.
  - `ERROR_TOKEN` for `ANY_CHAR`.
- Parity rules handled in the fixup pass:
  - Ties go to the first-defined token: `hab`, `head` → HEX; `b01` → BIN; `d12` → DEC; `if` → keyword.
  - `ifx{` → `if`, `x{`.
  - `8hFFx{` → HEX `8hFF`, `x{`.
  - REAL may start with `-` (`a-1.5` → `a`, REAL `-1.5`); this is kept for parity.
  - INT `_` is valid.

**Parser core (`parser/`)**
- `Parser` provides `nth(n)`, `at`, `at_ts`, `bump`, `eat`, `expect`, `eat_nls`, `err_recover(msg, TokenSet)`, `start() -> Marker`, `Marker::complete/precede/abandon`, plus a lookahead helper that skips NL tokens.
- `TokenSet` is a `u128`/`u256` bitset.
- `Sink` attaches leading comments to the following node, as rust-analyzer does.

**Grammar modules (`parser/grammar/`)**, one function per ANTLR rule:
- `items.rs`:
  - `source`, `global`, `globalStat`
  - `module`
  - `paramList`, `paramDec`, `portList`, `portDec`
  - `unsupported_testbench`: error and skip (see Unsupported testbench constructs)
- `types.rs`:
  - `signalWidth`, `arraySize`, `structType`
  - `structConst`, `structMemberConst`
  - `bitSelection`, `arrayIndex`, `bitSelector`, `signal`
  - `name`
- `stats.rs`:
  - `moduleBody`, `stat`
  - Declarations: `constDec`, `sigDec`, `dffDec`, `enumDec`, `structDec`
  - Instances and connections: `moduleInst`, `instCons`, `conList`, `connection`, `assignBlock`
  - `unsupported_test_or_fun`: error and skip for `test`/`fun`
- `always.rs`:
  - `alwaysBlock`, `block` (braced or a single statement), `alwaysStat`
  - `assignStat`, `ifStat`/`elseStat`, `repeatStat`
  - `caseStat`, `caseElem`, `caseBlock`, `caseJunk`
  - `function` calls used as statements
- `expr.rs`: the Pratt parser, primaries, `function`, and `number`.

**Statement dispatch**
- In module bodies, a leading `name name` means a `moduleInst`, and a leading `.` or `#` means an `assignBlock`.
- In always blocks, a leading `name` means `assignStat`, `$id` means a function statement, and `sig`/`signed` means `sigDec`.

**Expression precedence** (tightest first; binary operators are left-associative and ternary is right-associative):

| Level | ANTLR label | Operators |
|---|---|---|
| 1 | ExprDup | postfix `x{ e }` |
| 2 | ExprInvert / ExprNegate | prefix `~` `!` / `-` |
| 3 | ExprMultDiv | `*` `/` |
| 4 | ExprAddSub | `+` `-` |
| 5 | ExprShift | `>>` `<<` `<<<` `>>>` |
| 6 | ExprBitwiseAnd | `&` |
| 7 | ExprBitwiseXor | `^` |
| 8 | ExprBitwiseOr | `\|` |
| 9 | ExprReduction | prefix `\|` `&` `^` (its operand absorbs levels 1–8, e.g. `\|a&b` = `\|(a&b)`) |
| 10 | ExprCompare | `<` `>` `==` `!=` `>=` `<=` |
| 11 | ExprLogicalAnd | `&&` |
| 12 | ExprLogicalOr | `\|\|` |
| 13 | ExprTernary | `? :` (right-associative as in ANTLR and SystemVerilog) |

More expression rules:
- A prefix operator parses its operand at its own level.
- `NL*` is allowed before a binary or postfix operator: the parser peeks past NLs and only consumes them when an operator follows.
- `+`/`-` followed by `:` is not treated as a binary operator, so `[a+:b]` parses as a fixed-width bit selector.
- Primaries: signal, number, `<…>(…)` struct constant, `$fn(…)`, `( e )`, `c{ … }`, `{ … }` (array).

**Unsupported testbench constructs**
- On `testbench` at item level, or `test`/`fun` in a module body:
  1. Open an `ERROR` node and emit a single error covering the construct.
  2. Consume tokens up to the first `{` and then through its balanced `}`, via a shared `skip_balanced_braces` helper.
  3. If a recovery token (an item keyword, or a `}` that closes the parent) shows up before any `{`, stop there.
- Nothing inside the skipped region is reported, so one testbench doesn't flood the diagnostics.

**Error recovery**
- Item-level recovery set: `module global testbench` (`testbench` stays in the set so recovery can resync on it).
- Statement-level recovery: NL, `;`, `}`, plus statement-start keywords.
- List-level recovery: `,`, `)`, `]`, `}`.
- `expect()` reports the error without consuming the token. Unexpected tokens are wrapped in `ERROR` nodes.

**`caseJunk`**: a single-character letter, digit or `$` token that appears where a case statement could start, and doesn't form a valid statement, is wrapped in a `CASE_JUNK` node with no syntax error, as in ANTLR. Semantic passes will flag it later.

### Data Models / Contracts
```rust
// lib.rs
pub fn parse(text: &str) -> Parse;
pub fn lex(text: &str) -> Vec<Token>;
pub struct Parse { green: GreenNode, errors: Vec<SyntaxError> }
impl Parse {
    pub fn syntax_node(&self) -> SyntaxNode;
    pub fn tree(&self) -> ast::SourceFile;
    pub fn errors(&self) -> &[SyntaxError];
    pub fn debug_tree(&self) -> String; // tree + errors, used by snapshots/CLI
}
pub struct SyntaxError { pub message: String, pub range: TextRange }

// syntax_kind.rs
#[repr(u16)] pub enum SyntaxKind { /* tokens..., nodes..., ERROR, __LAST */ }
pub enum LucidLanguage {} // impl rowan::Language
pub type SyntaxNode = rowan::SyntaxNode<LucidLanguage>; // + SyntaxToken, SyntaxElement
macro_rules! T { ... }    // T![module], T![x{], T![;] ...

// ast
pub trait AstNode { fn can_cast(k: SyntaxKind) -> bool; fn cast(n: SyntaxNode) -> Option<Self>; fn syntax(&self) -> &SyntaxNode; }
// e.g. Module::name(), param_list(), port_list(), body(); SigDec::is_signed(), name(), width(), init();
// enum Item { Global, Module }, enum Stat { Const, Sig, Enum, Dff, ModuleInst, Assign, Always, Struct }, enum AlwaysStat {...},
// enum Expr { Signal, Literal, StructConst, FunctionCall, Group, Concat, Dup, Array, Prefix, Bin, Ternary }
// BinExpr::op() -> Option<BinOp>; PrefixExpr::op() -> Option<PrefixOp /* Invert, Not, Negate, ReduceOr, ReduceAnd, ReduceXor */>
```
**Node kinds** (one per rule):
- Top level and module headers: `SOURCE_FILE GLOBAL MODULE PARAM_LIST PARAM_DEC PARAM_DEFAULT PARAM_CONSTRAINT PORT_LIST PORT_DEC PORT_DIRECTION`.
- Types and struct constants: `SIGNAL_WIDTH ARRAY_SIZE STRUCT_TYPE STRUCT_CONST STRUCT_MEMBER_CONST`.
- Module body statements and connections: `MODULE_BODY CONST_DEC SIG_DEC DFF_DEC ENUM_DEC MODULE_INST INST_CONS CON_LIST SIG_CON PARAM_CON ASSIGN_BLOCK STRUCT_DEC STRUCT_MEMBER ALWAYS_BLOCK`.
- Always-block statements: `BLOCK ASSIGN_STAT CASE_STAT CASE_ELEM CASE_BLOCK CASE_JUNK IF_STAT ELSE_STAT REPEAT_STAT FUNCTION_STAT`.
- Signals and bit selection: `SIGNAL BIT_SELECTION ARRAY_INDEX BIT_SELECTOR_CONST BIT_SELECTOR_FIX_WIDTH NAME`.
- Expressions: `FUNCTION_CALL LITERAL GROUP_EXPR CONCAT_EXPR DUP_EXPR ARRAY_EXPR PREFIX_EXPR BIN_EXPR TERNARY_EXPR`.
- Errors: `ERROR`. This also wraps any skipped testbench, `test` or `fun` construct.

`semi` tokens stay inside their statement node.

### File Structure
```
Cargo.toml                      # MODIFIED: virtual workspace (members = crates/*), workspace deps
src/main.rs                     # REMOVED (moved to alchitry_cli)
crates/lucid_syntax/
  Cargo.toml
  src/lib.rs                    # parse(), lex(), Parse, re-exports
  src/syntax_kind.rs            # SyntaxKind, LucidLanguage, T!
  src/lexer.rs                  # logos raw lexer + fixup/classify pass
  src/error.rs                  # SyntaxError
  src/parser/mod.rs             # Parser, Marker, TokenSet
  src/parser/event.rs
  src/parser/sink.rs            # events -> GreenNode, trivia attachment
  src/parser/grammar/{mod,items,types,stats,always,expr}.rs
  src/ast/{mod,nodes,ops}.rs    # AstNode, ast_node!/ast_enum!, typed nodes, op enums
  tests/lexer.rs                # lexer parity unit tests
  tests/parser_snapshots.rs     # insta over test_data/parser/{ok,err}/*.luc
  tests/corpus.rs               # zero-error + lossless + truncation robustness
  tests/ast.rs                  # typed AST accessor tests
  test_data/parser/ok/*.luc     # one file per grammar construct
  test_data/parser/err/*.luc    # recovery cases
  test_data/corpus/**/*.luc     # vendored Alchitry Labs V2 library (with SOURCE.md noting commit)
  test_data/corpus_testbench/**/*.luc # vendored files containing testbenches (expect only "not supported" errors)
  tests/snapshots/              # insta snapshots
crates/alchitry_cli/
  Cargo.toml                    # bin name = "alchitry"
  src/main.rs                   # `alchitry parse <file> [--tokens]`
```

### Architecture Diagram
```mermaid
graph LR
  Src[source text] --> Logos[logos raw lexer]
  Logos --> Fixup[fixup and classify]
  Fixup --> Tokens
  Tokens --> Parser[grammar fns + Pratt]
  Parser --> Events
  Events --> Sink
  Tokens --> Sink
  Sink --> Green[rowan GreenNode]
  Sink --> Errors
  Green --> AST[typed AST]
  AST --> CLI[alchitry_cli]
```

### Risks
- **Newline ambiguity.** For example, in `a = b` followed by a newline and `- c`, ANTLR continues the expression greedily. The parser does the same (it peeks past NLs for a binary operator). Snapshot tests cover this.
- **Lexer ties and the `x{` predicate** are subtle. Each rule gets a dedicated unit test with the expected ANTLR token stream.
- **Corpus failures may come from grammar drift**, not parser bugs. Each failure is checked against `Lucid.g4` before the parser is changed, and the vendored commit hash is recorded.
- **Some upstream `.luc` files contain testbenches.** Files whose source contains a `testbench` item are not part of the zero-error corpus. They go into `test_data/corpus_testbench/`, where they must produce only the "not supported" errors and their non-testbench items must parse cleanly.
- **The project path ends with a space** (`AlchitryCore `). Paths in scripts and tests are always quoted, and tests use `CARGO_MANIFEST_DIR`.

# Testing

### Validation Approach
Run `cargo test --workspace` and `cargo clippy --workspace` at the end of every stage. Parity is checked through:
- lexer token-stream tests
- grammar-construct snapshots
- the vendored real-world corpus, which must parse with zero errors

### Key Scenarios
- **Lexer**:
  - keywords vs identifiers
  - HEX/BIN/DEC vs TYPE_ID ties (`head`, `hello`, `b01`, `bad`)
  - `x{` splitting (`ax{`, `fooxx{`, `8hFFx{`)
  - `c{`, `#(`, `<<<`, REAL with a leading `-`
  - STRING escapes, comments, CRLF newlines
- **Snapshots (`test_data/parser/ok`)**:
  - global with struct/const/enum; module with params (default, `~`, constraint) and ports (`signed`, arrays, struct types)
  - each `stat` kind; nested assign blocks; module instances with arrays and connections
  - always with if/else, case with default, repeat, function statements, single-statement blocks
  - every expression alternative and every precedence level, e.g. `|a&b`, `-a*b`, `a?b:c?d:e`, `a x{b}`, `[a+:b]`, `[a-:b]`, `[a:b]`
  - `semi` as NL vs `;`; optional trailing commas wherever the grammar allows them
- **Corpus**: every vendored non-testbench `.luc` file parses with zero errors, and `syntax_node().text() == input`. Testbench-containing files produce only the "not supported" errors.
- **Typed AST**: accessors return the expected names, widths, ops and child statements for sample modules.
- **CLI**: `cargo run -p alchitry_cli -- parse <corpus file>` prints a tree and no errors.

### Edge Cases
- Recovery snapshots (`test_data/parser/err`):
  - missing `)` in a port list
  - an unterminated module body
  - a garbage token inside an always block
  - a missing expression after `=`
  - an error in one module that leaves the following module intact
  - `caseJunk` accepted without error
  - a `testbench` item between two modules: one error, both modules parse intact
  - `test` and `fun` blocks inside a module body: one error each, and the surrounding statements are intact
  - `testbench` with no body (EOF, or a `module` keyword next): recovery stops at the item keyword
  - `test` used as a signal name: an error, as in ANTLR, because the keyword is reserved
- Robustness: every prefix truncation of several corpus files (and a few byte-mutated inputs) parses without panicking and stays lossless.
- Empty file, a file with only comments or NLs, and a file without a trailing newline.

### Test Changes
All tests are new: `tests/lexer.rs`, `tests/parser_snapshots.rs`, `tests/corpus.rs`, `tests/ast.rs`, plus `insta` snapshots under `crates/lucid_syntax/tests/snapshots/`.

# Delivery Steps

### ✓ Step 1: Scaffold workspace, SyntaxKind and parity lexer
The workspace builds, and `lucid_syntax::lex` produces the same token stream as the ANTLR lexer.

- Convert the root `Cargo.toml` into a virtual workspace (`resolver = "3"`) with workspace dependencies `logos`, `rowan` and `insta`. Remove `src/main.rs`.
- Create `crates/lucid_syntax` with:
  - `syntax_kind.rs`: every token and node kind, `LucidLanguage`, the `T!` macro, and the SyntaxNode/Token aliases
  - `error.rs`
- Implement `lexer.rs`:
  - logos raw tokens (punctuation, `c{`, `x{`, `#(`, numbers, STRING, REAL, FUNCTION_ID, NEWLINE, trivia, and `ERROR_TOKEN` for any other character)
  - a fixup pass for `x{` truncation and re-lexing
  - word classification in order: keyword → HEX/BIN/DEC (whole-word match) → CONST_ID → SPACE_ID/TYPE_ID
- Add `tests/lexer.rs` covering every tie and predicate case listed in Testing.

### ✓ Step 2: Parser infrastructure, top-level items and debug CLI
`parse()` builds a lossless rowan tree for globals and module headers, rejects `testbench` items with a single error, and `alchitry parse` prints the result.

- Add `parser/mod.rs`:
  - `Parser`, with lookahead that skips NL, plus `eat_nls`, `expect` and `err_recover`
  - `Marker` (complete/precede/abandon)
  - `TokenSet`
- Add `parser/event.rs` and `parser/sink.rs`: replay events into `GreenNodeBuilder`, attach whitespace and comment trivia, and collect `SyntaxError`s.
- Add the `Parse` API (`syntax_node`, `errors`, `debug_tree`) in `lib.rs`.
- Add `grammar/items.rs` (`source`, `global`/`globalStat`, `module`, `paramList`/`paramDec`, `portList`/`portDec`/`portDirection`).
- Add `skip_balanced_braces` and `unsupported_testbench`: wrap the construct in an `ERROR` node with the "not supported; use a Python testbench" message, and skip it.
- Add `grammar/types.rs` (`name`, `signalWidth`, `arraySize`, `structType`).
- Stub `moduleBody` and the expression parser so that brace-delimited bodies are consumed.
- Create `crates/alchitry_cli` (binary `alchitry`) with `parse <file> [--tokens]`, printing the debug tree and `line:col: message` errors.
- Set up the `insta` snapshot harness over `test_data/parser/{ok,err}/*.luc`, with the first header snapshots.

### ✓ Step 3: Pratt expression parser and signals
Every `expr` alternative parses with ANTLR precedence and associativity.

- Implement `grammar/expr.rs`:
  - binding powers for the 13 levels; left associativity for binary operators and right associativity for the ternary
  - prefix `~ ! -` and the low-precedence reduction `| & ^`
  - postfix `x{ }` dup
  - `NL*` allowed before binary operators
  - the `+:`/`-:` exclusion
- Primaries:
  - `LITERAL` (HEX BIN DEC INT STRING)
  - `SIGNAL` with `BIT_SELECTION`/`ARRAY_INDEX`/`BIT_SELECTOR_CONST`/`BIT_SELECTOR_FIX_WIDTH` and `.member` chains
  - `STRUCT_CONST` with `STRUCT_MEMBER_CONST`
  - `FUNCTION_CALL` (`$id(...)`, with REAL arguments allowed)
  - group, `c{}` concat, `{}` array
- Fill in the parameter-default, constraint and array-size expressions in item headers.
- Add snapshot files for each precedence level and the tricky cases (`|a&b`, `-a*b`, `a?b:c?d:e`, `a x{b}`, newline continuation).

### ✓ Step 4: Module body and always-block statements
Every `stat` and `alwaysStat` construct parses, including `caseJunk`, and newline/`;` statement terminators behave as in ANTLR.

- Implement `grammar/stats.rs`:
  - `moduleBody`, plus `stat` dispatch: `name name` → instance; `.`/`#` → assign block; keywords → declarations
  - declarations: `constDec`, `sigDec`, `dffDec`, `enumDec`, `structDec`/`structMember`
  - instances and connections: `moduleInst`, `instCons`, `conList`, `connection`/`sigCon`/`paramCon`, nested `assignBlock`
  - `test`/`fun` in a module body: a single "not supported" error, then skip via `skip_balanced_braces`
  - a shared `semi()` helper
- Implement `grammar/always.rs`:
  - `alwaysBlock`; `block` (braced or a single statement)
  - statements: `assignStat`, `ifStat`/`elseStat`, `repeatStat`, function statements, `sigDec`
  - `caseStat`/`caseElem`/`caseBlock`, with `CASE_JUNK` accepted without an error
- Add `ok` snapshots for every supported statement kind, for optional trailing commas, and for NL vs `;` terminators.
- Add `err` snapshots for a testbench between modules and for `test`/`fun` blocks inside a module.

### ✓ Step 5: Error recovery and vendored corpus parity
Malformed input produces localized errors and `ERROR` nodes, and every non-testbench Alchitry Labs library file parses with zero errors.

- Define recovery `TokenSet`s at item, statement and list level.
- Use `expect()` without consuming the token, and wrap unexpected tokens in `ERROR` nodes. Guarantee the parser always makes progress, with a debug assertion against infinite loops.
- Vendor every `*.luc` file from Alchitry-Labs-V2 `src/main/resources` (shallow sparse clone), with a `SOURCE.md` recording the commit:
  - files without a `testbench` go into `test_data/corpus/`
  - files containing a `testbench` go into `test_data/corpus_testbench/`
- Add `tests/corpus.rs`:
  - zero errors and a lossless round trip for every `corpus/` file
  - for `corpus_testbench/` files: only "not supported" errors, and a lossless round trip
  - prefix-truncation and mutation robustness: no panics, output still lossless
- Add `err` recovery snapshots (missing `)`, unterminated body, garbage in an always block, missing expression, an error isolated to one module).
- Fix parser parity bugs revealed by the corpus, checking each one against `Lucid.g4`.

### ✓ Step 6: Typed AST layer
Downstream crates can walk the tree through typed accessors instead of raw `SyntaxKind`s.

- Add `ast/mod.rs`: the `AstNode` trait, the `ast_node!`/`ast_enum!` macros, and `support::child`/`children`/`token` helpers.
- Add `ast/nodes.rs`:
  - typed structs for every node kind
  - enums `Item` (`Global`, `Module`), `GlobalStat`, `Stat` (no test or function variants), `AlwaysStat`, `Connection`, `Expr`
  - accessors such as `Module::name/param_list/port_list/body`, `SigDec::is_signed/name/width/init` and `CaseElem::is_default/expr/block`
- Add `ast/ops.rs`: `BinOp` and `PrefixOp` enums, plus `BinExpr::op()`, `lhs()`, `rhs()` and `PrefixExpr::op()`.
- Add `Parse::tree() -> ast::SourceFile`.
- Add `tests/ast.rs` checking the accessors on corpus samples, plus a test that every corpus node casts to its typed wrapper.