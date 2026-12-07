---
sessionId: session-261204-082050-1kuz
---

# Requirements

### Overview & Goals
This is step 2 of `../goals.md`: Lucid semantic error checking, at minimum matching what Alchitry Labs V2 checks today (its `hdl/lucid/parsers/*`, `hdl/ExprEvaluator.kt` and `hdl/values/*`, at the same commit `c1524e1` as the vendored corpus). The checks cover:
- expression widths and values
- bounds
- parameter constraints
- instantiation and connection rules
- driver and usage analysis

Semantic diagnostics and the existing syntax errors from `lucid_syntax` come out through **one unified, ordered diagnostic stream**. The same stream will later carry SystemVerilog diagnostics and be what the LSP publishes. The engine is incremental (salsa), so the LSP gets real-time checking. Its elaboration result (an instance tree with concrete parameters) will be reused by the SystemVerilog translator.

### Scope
**In scope**
- Parse and check SystemVerilog/Verilog sources with `astli` behind a narrow `sv_adapter` crate.
- Add a mixed-language `alchitry_project` host and CLI support so SV diagnostics join the existing unified stream and SV modules provide Lucid external interfaces.
- Vendor a small upstream SystemVerilog corpus and cover preprocessing, diagnostics, lint and interface extraction.
- New crate `crates/alchitry_diagnostics`: a language-agnostic `Diagnostic` model, a line index, and text rendering.
- New crate `crates/lucid_analysis`: a salsa database with these parts:
  - multi-file project index and name resolution
  - a 4-state value and width model
  - constant expression evaluation
  - the checks listed in the Check Catalogue
  - generic per-module checking
  - full elaboration from an optional top module
- External module interfaces (Verilog/SV/IP modules with no Lucid source), supplied either as Lucid header stubs or as `ModuleInterface` data. The future SV adapter plugs in here.
- Driver and usage analysis (never read, never driven, multiple drivers, latches from partial driving, read before write).
- CLI command `alchitry check`.
- Tests:
  - unit tests for values and widths
  - per-category snapshot fixtures
  - a zero-error check of the vendored corpus (component library and every example project)
  - incrementality tests
  - robustness tests

**Out of scope**
- SV formatting, per-instance SV re-elaboration with Lucid parameter overrides, checking SV-to-Lucid port connections, and the translator.
- The LSP server, quick fixes, and simulation.
- Parsing `.alp` project files. The CLI takes files and directories.
- Testbench semantics. Test-only built-ins (`$tick`, `$silent_tick`, `$assert`, `$print`) are reported as unsupported.
- Timing or synthesis-level checks beyond what Alchitry Labs does.

### Check Catalogue
This is the minimum set: every diagnostic site found in the Alchitry Labs sources. Message wording follows Alchitry Labs, and so does severity (`reportError` becomes an error, `reportWarning` a warning). Each check gets a stable code.

| Category | Checks |
|---|---|
| Naming | Case rules for each kind:<br>- module, sig, dff, instance, port, struct, struct member, repeat variable: lowercase first letter<br>- param: `[A-Z][A-Z0-9_]*`<br>- const and enum member: all caps<br>- enum and global: uppercase first letter, plus at least one lowercase letter<br>Also: `WIDTH` is reserved inside enums |
| Duplicates | Duplicate names for:<br>- modules and globals (project-wide)<br>- params and ports<br>- body declarations: sig, dff, instance, const, enum, struct<br>- enum members and struct members<br>- repeat variables<br>Also: a port or param assigned twice in connections |
| Resolution | Unknown:<br>- signal<br>- member or struct type<br>- global namespace<br>- module<br>- function<br>Also:<br>- "not a signal"<br>- "not an array"<br>- instantiation loops |
| Constants | These must be constant:<br>- const values<br>- array sizes<br>- repeat counts<br>- dup counts<br>- case conditions<br>- the `$resize`/`$width` size arguments<br>Number rules:<br>- "must be a number" (no x/z) and "fits in an integer"<br>- array size > 0, repeat count ≥ 0, repeat step ≠ 0, dup count > 0<br>Also: an unresolved const width gets the `$resize` hint |
| Widths and dimensions | - Operator dimension rules: only 1-D values for arithmetic, shift, negate and compare; matching dimensions for bitwise ops and ternary branches<br>- concat and array-builder element dimensions; no structs in concat or dup<br>- assignment, sig-init, dff-init and connection width compatibility (error), and truncation (warning)<br>- struct constants: unknown, missing and wrong-width members<br>- literal too wide (warning)<br>- case value wider than the case expression<br>- if, case and selector values must be simple |
| Bounds | - Constant bit selection `[i]` and `[hi:lo]` inside the width<br>- fixed-width `[s+:w]` and `[s-:w]` inside the width<br>- constant array index inside the array size<br>- `$width` dimension index in range<br>- selection on a value that isn't an array |
| Built-in functions | Checks for `$clog2 $pow $reverse $flatten $build $signed $unsigned $cdiv $resize $width $fixed_point $c_fixed_point $f_fixed_point $is_sim`:<br>- argument counts<br>- "can only be used on constants"<br>- real-argument rules<br>- NaN, zero and negative arguments<br>- fits in 32 bits<br>- not-flat and not-array arguments<br>- the `$build` divisibility rule<br>Also:<br>- test-only functions are unsupported<br>- warning: divisor not a constant power of 2 |
| Parameters | - Missing default value<br>- the default must satisfy the constraint<br>- the constraint is checked at every instantiation, with concrete values<br>- missing required or unknown params<br>- param width must be compatible with the default's width<br>- a param without a default must be 1-D<br>- instance-array param dimensions |
| Instances and connections | - Missing required ports and unknown ports<br>- outputs can't be connected directly<br>- an inout must connect to an inout, and only once<br>- no inouts in connection blocks of arrayed instances<br>- instance-array signal dimensions, and identical port widths across an instance array<br>- port width match |
| DFF | - `clk` is required<br>- `rst` and `arst` are mutually exclusive<br>- unknown dff params and signals<br>- `clk`/`rst` must reduce to 1 bit (error), and are truncated if wider (warning)<br>- init width and dimensions |
| Statements | - Writing a read-only signal<br>- a signal that already has a driver (multiple drivers)<br>- duplicate case values<br>- `repeat` takes 1–4 arguments<br>- `CASE_JUNK` is flagged |
| Drivers and usage | - input never read; output never driven; inout not connected, never read or never driven<br>- const never used<br>- sig read without a driver; sig never read<br>- dff `d` never driven; dff `q` never read<br>- instance ports never read, never driven or not connected<br>- a signal not driven on every path of its always block (latch)<br>- a sig read before it is written in an always block |

### User Stories
- As a Lucid developer, I want to run `alchitry check src/` and get one sorted list of syntax and semantic errors and warnings with source snippets.
- As the future LSP, I want to update one file's text and ask for that file's diagnostics, with only the affected modules re-checked.
- As the future SV translator, I want the elaborated instance tree with concrete parameter values and resolved widths.
- As the future SV adapter, I want to register external module interfaces without touching Lucid analysis code.

### Functional Requirements
- **Unified stream**: `project_diagnostics(db, project)` returns syntax and semantic diagnostics for every file, and `file_diagnostics` returns them for one file.
  - Order is deterministic: file path, then start offset, then severity, then code.
  - Exact duplicates are removed.
  - Every diagnostic has: severity, code, message, file, primary range, optional secondary labels (for example, "previously declared here"), notes, and origin.
- **No cascades**:
  - Expressions that contain `ERROR` nodes or are missing children evaluate to an unknown (poison) value, with no diagnostic.
  - An unresolved name is reported once, and checks that depend on its unknown width or value are skipped.
- **Generic check**: every Lucid module is checked once, using its default parameter values. A param without a default is an unknown value with Fixed constness.
- **Elaboration**: if `top` is set, each instance is checked recursively with its concrete parameters.
  - This covers constraints, bounds and widths.
  - Instantiation loops are reported.
  - Diagnostics that only appear under concrete parameters get a note: ``in instance `top.a.b` (WIDTH = 8)``.
- **Externals**: an external module's ports and params feed instance checks. No body or driver checks run inside it.
- **Corpus**: the vendored component library, and every example project together with that library, produce zero errors when the Xilinx/IP external stubs are supplied.
- **Robustness**: there is no panic on any input, including truncated and mutated corpus files.
- **CLI**:
  - Command: `alchitry check <paths...> [--top <module>] [--extern <stub.luc>]... [--format short|rich]`.
  - Directories are searched recursively for `*.luc`.
  - `short` prints `path:line:col: severity[code]: message`.
  - `rich` adds the source line, carets, labels and notes.
  - The exit code is 1 if any error is reported.

### Non-Functional Requirements
- **Incremental**: editing inside one module's body doesn't re-execute other modules' body checks. This is verified with salsa's event log.
- Values have arbitrary width (using `num-bigint`), with no 64-bit limit.
- Edition 2024 on stable Rust, with no build-time codegen.
- New dependencies:
  - `salsa 0.28`, `num-bigint`, `num-traits`, `text-size`
  - `alchitry_diagnostics` depends only on `text-size`

# Technical Design

### Current Implementation
- `crates/lucid_syntax`:
  - `parse(text) -> Parse { green: GreenNode, errors: Vec<SyntaxError { message, range }> }`, defined in `lib.rs` and `error.rs`.
  - Typed AST in `ast/nodes.rs`: `Module`, `ParamDec` (`default()`, `constraint()`), `PortDec`, `SigDec`, `DffDec`, `ModuleInst`, `InstCons`, `ConList`, `SigCon`/`ParamCon`, `AssignBlock`, `AlwaysBlock`, `Block`, `AssignStat`, `CaseStat`, `IfStat`, `RepeatStat`, `Signal`, `BitSelection`, the `Expr` enum, and more.
  - Operator enums in `ast/ops.rs` (`BinExpr::op()`, `PrefixExpr::op()`).
  - `GreenNode` is `Eq + Hash`, so it can be returned from salsa queries.
- `crates/alchitry_cli/src/main.rs` has only `parse <file> [--tokens]`, and prints `line:col: message` through a local `line_column` helper.
- Workspace dependencies (root `Cargo.toml`): `logos`, `rowan`, `insta`.
- Reference behavior in Alchitry Labs (`src/main/kotlin/com/alchitry/labs2/parsers/`):
  - Stages, run in order (`hdl/lucid/parsers/ParseStage.kt`): ModuleInternals, then Drivers, then Evaluation, then ErrorCheck.
  - Checks are split across `ExprParser`, `BitSelectionParser`, `BlockParser`, `TypesParser`, `ModuleParser`, `SignalDriverParser`, `ConstantParser`, `EnumParser`, `StructParser` and `GlobalParser`.
  - Expression semantics are in `hdl/ExprEvaluator.kt`.
  - Values and widths are in `hdl/values/*` (`SignalWidth`, `BitListValue`, `UndefinedValue`).
  - Constness is `ExprType` (Dynamic, Known, Fixed, Constant), and the built-ins are in `hdl/types/Function.kt`.
- The corpus (`crates/lucid_syntax/test_data/corpus/library/{components,projects}`) instantiates non-Lucid modules: `clk_wiz_0`, `clk_wiz_hd`, `mig_7series_0`, `ibufds`, `obufds`, `idelayctrl`.

### Key Decisions
- **Salsa query database** (chosen by you). Inputs, tracked functions, interned ids, and an accumulator for diagnostics. Salsa usage stays in `lucid_analysis`, so the LSP just owns an `AnalysisDatabase`.
- **Generic check plus optional full elaboration** (chosen by you). `check_module(module, env)` is one memoized query:
  - The generic pass calls it with the default environment.
  - Elaboration calls it with concrete environments.
  - Identical `(module, env)` pairs are shared.
  - The SV translator will reuse `elaborate`.
- **`alchitry_diagnostics` crate** (chosen by you). It is language-agnostic, and `lucid_analysis` converts `SyntaxError`s into it. The diagnostics crate doesn't depend on `lucid_syntax`.
- **No separate HIR.** Queries work on the typed AST of the cached `parse_file`.
  - Incrementality comes from **position-independent results**. `ModuleSignature` and `GlobalScope` contain no `TextRange`s, so salsa backdates them when only a body or an offset changes.
  - Ranges are re-derived from the AST when a diagnostic is emitted.
  - This avoids building a lowering layer now. A HIR can be introduced later behind the same queries.
- **Value model ported from Alchitry Labs.**
  - 4-state bits (`0 1 x z`), with arbitrary-width arithmetic through `num-bigint`.
  - Every expression yields `ExprInfo { value, constness }`, and its width is `value.width()`.
  - Dynamic signals carry all-`x` values of their declared width, as in Alchitry Labs. This lets one evaluator compute widths and constant values together.
- **Poison values stop cascades.** `Width::Unknown` and `Value::Undefined(Width::Unknown)` come from errors or unresolved names, and every width or value check is skipped when an operand is poisoned.
- **Driver analysis is a separate query.** It runs over the `ModuleFacts` (reads and writes per signal and bit range) produced by `check_module`, mirroring Alchitry Labs' separate Drivers stage. It runs only for the generic environment, so the warnings aren't duplicated for each instance.
- **Stable codes and wording.** `codes.rs` lists each check as a `const` code (`L0101`…) with its default severity and a doc comment pointing to the Kotlin source site.
  - Syntax errors use code `L0001`.
  - Unsupported testbench constructs use `L0002`.

### Proposed Changes
**Query pipeline (`lucid_analysis`)**
1. `parse_file(file)` wraps `lucid_syntax::parse`. It emits syntax diagnostics: `L0001`, plus `L0002` for the existing "not supported; use a Python testbench" messages.
2. `project_index(project)` maps module and global names to definitions across `files` and `extern_files`, plus `externals`. It reports project-wide duplicates.
3. `global_scope(global)` evaluates global consts, enums (members plus the implicit `WIDTH`) and structs.
4. `module_signature(module)` produces params (default expression value, whether a constraint exists) and ports (direction, signed, width as a `WidthExpr` that may depend on params). It also runs the naming and duplicate checks for the header.
5. `module_interface(module_ref, env)` resolves port widths under a `ParamEnv`. It works for both Lucid and external modules.
6. `check_module(module, env)` is the body checker:
   - builds the scope
   - evaluates every expression
   - checks declarations, statements, selections and bounds, instances, connections and dffs
   - checks parameter constraints of child instances, using `module_interface` of each child with the env built from the connections
   - returns `ModuleFacts`
7. `module_drivers(module)` runs the driver and usage analysis over the generic `ModuleFacts`.
8. `elaborate(project)` runs when `top` is set:
   - It recursively builds `InstanceNode`s with concrete `ParamEnv`s.
   - It detects loops with an instantiation stack.
   - It calls `check_module` for each new `(module, env)` pair.
9. `project_diagnostics(project)` and `file_diagnostics(project, file)` collect the accumulated `Diagnostics` from all of the above, then convert, attach elaboration notes, sort and dedup them.

**Scope and resolution (`scope.rs`)**: names are looked up in this order:
1. repeat variables, then local declarations: `sig`, `dff` (`.d`, `.q`, plus ports such as `.clk`), instances (`inst.port`, arrays of instances), `const`, `enum`, `struct`
2. params, then ports
3. globals (`Global.CONST`, `Global.Enum.MEMBER`, `Global.struct`)

Member access and struct members are resolved through the `StructType` in the width.

**Expression evaluator (`eval/expr.rs`)**: a port of `ExprEvaluator.kt`, with results memoized per expression node within one `check_module` run.

| Expression | Result width (w = operand width) | Notes |
|---|---|---|
| INT / DEC / HEX / BIN | explicit width, or the minimum number of bits (at least 1) | warning if the value is wider than an explicit width |
| STRING | an array of 8-bit characters | an empty string is an error |
| `+` `-` | max(w1, w2) + 1 | 1-D only |
| `*` | w1 + w2 | 1-D only |
| `/` | w1 | warning unless the divisor is a constant power of 2 |
| `<<` `<<<` | w + n if the amount n is constant, otherwise w | amount must be ≥ 0 and fit in an int |
| `>>` `>>>` | w | arithmetic for signed values |
| `&` `^` `\|` | merge (max), with matching dimensions | |
| unary `~`, unary `-` | w | 1-D only for negate |
| `!` and reductions | 1 | |
| compare, `&&`, `\|\|` | 1 | 1-D only for compare |
| `?:` | merge of the two branches | the condition must be simple |
| `c{}` | sum of the outer dimensions | compatible inner dimensions |
| `x{}` | outer dimension × count | the count must be constant and > 0 |
| `{}` array | adds an outer dimension | all elements have the same dimensions |

Constness is the minimum across operands. Signedness is `signed` only when all operands are signed.

**Built-ins (`eval/functions.rs`)**: one function per built-in, with the argument rules from `ExprParser.kt`.
- REAL arguments are allowed only where Alchitry Labs allows them, for example `$fixed_point`.
- Test-only functions report `L0003 unsupported` and evaluate to poison.

**Selection and bounds (`eval/selection.rs`)**
- Array indices are applied first, then bit selectors.
- Constant indices are bounds-checked against the current dimension.
- Dynamic indices are only checked for being simple, as in `BitSelectionParser.kt`.
- `[hi:lo]` gives width hi-lo+1. `[s+:w]` and `[s-:w]` need a constant `w`, and a constant `s` must stay in range.

**Statements (`check/stmts.rs`)**: assign, if, case and repeat follow `BlockParser.kt`.
- `repeat` takes `(count)`, `(var, count)`, `(var, count, start)` or `(var, count, start, step)`. The loop variable is a Known value, with width and signedness as in `BlockParser.kt`.
- Assignment checks:
  - target writability: a port input or a `.q` is read-only
  - a single driver per always-block target
  - width compatibility (error) and truncation (warning)

**Instances, params and dffs (`check/instances.rs`, `check/dff.rs`)**
- Connections are merged from enclosing `AssignBlock` `ConList`s and the instance's own `InstCons`. A duplicate assignment is an error.
- Params:
  - missing required params and unknown params are errors
  - each constraint is evaluated with the param bound to its concrete value, and a failure reports at the param connection
  - default values are checked against their constraint in `module_signature`
- Instance arrays apply the dimension rules to connected signals and params.
- dff checks: `clk`/`rst`/`arst` rules, the `INIT` param and its width.

**Driver analysis (`check/drivers.rs`)**
- `ModuleFacts` records reads and writes per signal and bit range for each source: an always block, a sig initializer, a connection, or an instance output.
- Usage warnings and errors follow `SignalDriverParser.kt`.
- For each always block, a path-sensitive pass over if/case/repeat finds bits that are written on some paths but not all of them (latch error), and sig reads that happen before a full write.

**Diagnostics crate (`alchitry_diagnostics`)**
- `Diagnostic`, `Severity`, `Label`, `Origin`, `FileId`.
- `sort_and_dedup`.
- `LineIndex`, with UTF-8 and UTF-16 columns (the LSP will need UTF-16).
- `render_short` and `render_rich` (snippet, carets, labels, notes), with no external dependencies.

**CLI (`alchitry_cli`)**: adds `check`. It builds an `AnalysisDatabase`, loads the files and extern stubs as inputs, sets `top`, prints the rendered stream, and exits with code 1 if there are errors. `parse` is kept, and switches to `LineIndex` for line/column output.

### Data Models / Contracts
```rust
// alchitry_diagnostics
pub struct FileId(pub u32);
pub enum Severity { Error, Warning, Info }
pub enum Origin { LucidSyntax, LucidSemantic, SystemVerilog }
pub struct Label { pub file: FileId, pub range: TextRange, pub message: String }
pub struct Diagnostic {
    pub severity: Severity, pub code: &'static str, pub message: String,
    pub file: FileId, pub range: TextRange,
    pub labels: Vec<Label>, pub notes: Vec<String>, pub origin: Origin,
}
pub fn sort_and_dedup(diags: &mut Vec<Diagnostic>, path_of: impl Fn(FileId) -> &Path);
pub struct LineIndex; // new(text), line_col(offset) -> (line, col_utf8), line_col_utf16(offset)
pub fn render_short(d: &Diagnostic, path: &Path, idx: &LineIndex) -> String;
pub fn render_rich(d: &Diagnostic, path: &Path, text: &str, idx: &LineIndex) -> String;

// lucid_analysis: database and inputs
#[salsa::db] pub trait Db: salsa::Database {}
#[salsa::db] #[derive(Default, Clone)] pub struct AnalysisDatabase { storage: salsa::Storage<Self> }
#[salsa::input] pub struct SourceFile { pub id: FileId, #[returns(ref)] pub path: PathBuf, #[returns(ref)] pub text: String }
#[salsa::input] pub struct ExternalModule { #[returns(ref)] pub interface: ModuleInterface }
#[salsa::input] pub struct Project {
    #[returns(ref)] pub files: Vec<SourceFile>,
    #[returns(ref)] pub extern_files: Vec<SourceFile>, // Lucid header stubs; bodies ignored
    #[returns(ref)] pub externals: Vec<ExternalModule>, // future SV adapter output
    #[returns(ref)] pub top: Option<String>,
}
#[salsa::accumulator] pub struct Diagnostics(pub Diagnostic);
#[salsa::interned] pub struct ModuleId<'db> { pub file: SourceFile, #[returns(ref)] pub name: String }
#[salsa::interned] pub struct GlobalId<'db> { pub file: SourceFile, #[returns(ref)] pub name: String }
#[salsa::interned] pub struct ParamEnv<'db> { #[returns(ref)] pub values: Vec<(String, ExprInfo)> }
#[derive(salsa::Supertype)] pub enum ModuleRef<'db> { Lucid(ModuleId<'db>), External(ExternalModule) }

// queries (all #[salsa::tracked])
fn parse_file(db, file: SourceFile) -> ParsedFile;              // GreenNode + Vec<SyntaxError>
fn project_index(db, p: Project) -> ProjectIndex;              // name -> ModuleRef / GlobalId
fn global_scope(db, p: Project, g: GlobalId) -> GlobalScope;
fn module_signature(db, p: Project, m: ModuleId) -> ModuleSignature; // no TextRanges
fn module_interface(db, p: Project, m: ModuleRef, env: ParamEnv) -> ModuleInterface;
fn default_env(db, p: Project, m: ModuleId) -> ParamEnv;
fn check_module(db, p: Project, m: ModuleId, env: ParamEnv) -> ModuleFacts;
fn module_drivers(db, p: Project, m: ModuleId);
fn elaborate(db, p: Project) -> Option<Elaboration>;
pub fn project_diagnostics(db, p: Project) -> Vec<Diagnostic>;
pub fn file_diagnostics(db: &dyn Db, p: Project, f: SourceFile) -> Vec<Diagnostic>;

pub struct ModuleInterface { pub name: String, pub params: Vec<ParamInfo>, pub ports: Vec<PortInfo> }
pub struct ParamInfo { pub name: String, pub default: Option<Value>, pub has_constraint: bool }
pub struct PortInfo { pub name: String, pub direction: Direction, pub signed: bool, pub width: Width }
pub struct Elaboration { pub root: InstanceNode }
pub struct InstanceNode { pub path: String, pub module: ModuleRef, pub env: ParamEnv, pub children: Vec<InstanceNode> }

// values
pub enum Bit { B0, B1, Bx, Bz }
pub struct BitList { pub bits: Vec<Bit> /* lsb first */, pub signed: bool }
pub enum Value { Bits(BitList), Array(Vec<Value>), Struct(StructTypeId, Vec<(String, Value)>), Undefined(Width) }
pub enum Width { Bits(u32), Array(u32, Box<Width>), Struct(StructTypeId), UnknownBits, UnknownArray(Box<Width>), Unknown /* poison */ }
pub enum Constness { Dynamic, Known, Fixed, Constant } // Ord; combine = min
pub struct ExprInfo { pub value: Value, pub constness: Constness }
// Width::{is_simple, is_compatible_with, can_assign, will_truncate, merge, select} mirror SignalWidth.kt
```

### File Structure
```
Cargo.toml                         # MODIFIED: workspace deps salsa, num-bigint, num-traits, text-size
crates/alchitry_diagnostics/       # NEW
  Cargo.toml
  src/lib.rs                       # Diagnostic, Severity, Label, Origin, FileId, sort_and_dedup
  src/line_index.rs                # LineIndex (UTF-8/UTF-16)
  src/render.rs                    # render_short, render_rich
crates/lucid_analysis/             # NEW
  Cargo.toml
  src/lib.rs                       # public API + re-exports
  src/db.rs                        # Db, AnalysisDatabase, inputs, interned ids, accumulator
  src/codes.rs                     # diagnostic codes + default severities + Kotlin references
  src/diag.rs                      # emit helpers, SyntaxError conversion, stream assembly
  src/syntax.rs                    # parse_file
  src/names.rs                     # naming-convention predicates
  src/index.rs                     # project_index, duplicates
  src/global.rs                    # global_scope
  src/signature.rs                 # module_signature, module_interface, default_env, extern stubs
  src/scope.rs                     # name resolution
  src/value/{mod,bits,width,ops}.rs
  src/eval/{mod,expr,functions,selection}.rs
  src/check/{mod,decls,stmts,instances,dff,drivers}.rs
  src/elaborate.rs
  tests/value.rs                   # width/value unit tables
  tests/check_snapshots.rs         # insta over test_data/check/{ok,err}/**/*.luc
  tests/corpus.rs                  # components + each project: zero errors
  tests/incremental.rs             # salsa event-log re-execution checks
  tests/stream.rs                  # unified stream ordering, dedup, cascade suppression
  test_data/check/ok/*.luc
  test_data/check/err/<category>/*.luc  # `//- file: name.luc` splits multi-file fixtures; `//- top: name` sets top
  test_data/externs/xilinx.luc     # header-only stubs: clk_wiz_0, clk_wiz_hd, mig_7series_0, ibufds, obufds, idelayctrl
  tests/snapshots/
crates/alchitry_cli/
  Cargo.toml                       # MODIFIED: depend on lucid_analysis, alchitry_diagnostics
  src/main.rs                      # MODIFIED: add `check`; `parse` uses LineIndex
```
The corpus is read in place from `../lucid_syntax/test_data/corpus` (via `CARGO_MANIFEST_DIR`), not copied.

### Architecture Diagram
```mermaid
graph LR
  Inputs[SourceFile and Project inputs] --> Parse[parse_file]
  Parse --> Index[project_index]
  Ext[ExternalModule and stubs] --> Index
  Index --> Glob[global_scope]
  Index --> Sig[module_signature]
  Sig --> Iface[module_interface]
  Glob --> Check[check_module]
  Iface --> Check
  Check --> Drivers[module_drivers]
  Check --> Elab[elaborate]
  Parse --> Acc[Diagnostics accumulator]
  Check --> Acc
  Drivers --> Acc
  Elab --> Acc
  Acc --> Stream[project_diagnostics]
  Stream --> CLI[alchitry check]
  Stream --> LSP[future LSP]
```

### Risks
- **Parity gaps.** The Kotlin logic is spread across many files.
  - Each `codes.rs` entry cites its source site at commit `c1524e1`.
  - Every catalogue row has at least one err fixture.
  - The corpus zero-error test catches false positives.
- **Corpus false positives from missing externals.** Unknown non-Lucid modules are covered by `test_data/externs/xilinx.luc`, and each stub is checked against how the corpus uses it.
- **Salsa API churn.** Pin `salsa = "0.28"`, keep macros in `db.rs`, and keep plain data types salsa-free.
- **Lost incrementality.** Any `TextRange` or `SyntaxNode` that leaks into a signature result defeats backdating. `tests/incremental.rs` guards this.
- **Elaboration blowup** on large instance arrays or deep hierarchies. Interned `ParamEnv`s mean each `(module, env)` pair is checked once. Instance arrays share one env.
- **Driver analysis precision.** Bit-range tracking with dynamic indices is treated conservatively (the whole signal), as in Alchitry Labs, to avoid false latch errors.
- **Project location.** The project is being moved to `/home/justin/RustroverProjects/AlchitryCore` (no trailing space). Tests use `CARGO_MANIFEST_DIR` and paths are never hard-coded, so nothing depends on the location. After the move, run `cargo clean` once to refresh Cargo's cached absolute paths.

# Testing

### Validation Approach
Run `cargo test --workspace` and `cargo clippy --workspace` at the end of every stage. The existing `lucid_syntax` tests must keep passing. Parity with Alchitry Labs is checked through:
- table-driven value and width unit tests
- one or more err fixtures per Check Catalogue row
- the corpus zero-error test, which catches false positives

### Key Scenarios
- **Values and widths** (`tests/value.rs`): each row of the width table is checked against hand-computed results from `ExprEvaluator.kt`:
  - `8d5 + 8d3` gives 9 bits
  - `a * b` gives the sum of the widths
  - `a << 3` gives w+3
  - `c{a, b}` gives the sum of the widths
  - `{a, b}` gives a 2×w array
- **Value semantics** (`tests/value.rs`): 4-state propagation (`x` through `+`), signed arithmetic, values wider than 64 bits, and `$clog2`, `$pow`, `$cdiv`, `$resize`, `$width`, `$fixed_point`, `$build`, `$reverse`, `$flatten`.
- **Check snapshots** (`test_data/check/err/<category>/`): every catalogue category has fixtures, and each snapshot holds the rendered short-format stream. For example:
  - a bad module, param or sig name
  - a duplicate sig, plus a duplicate module across two files
  - an unknown signal or struct member
  - a non-constant array size
  - assignment truncation (warning) and a dimension mismatch (error)
  - `a[8]` on an 8-bit signal, `a[3+:6]` on 8 bits, and an array index out of range
  - `$clog2` with two arguments, and `$resize` with a dynamic size
  - a default that fails its constraint; an instantiation `#W(3)` that fails `W % 2 == 0`; a missing required param
  - a missing port, an unknown port, a directly connected output, an inout connected to a sig
  - a dff without `clk`, and a dff with both `rst` and `arst`
  - duplicate case values, and a `repeat` with 5 arguments
  - an unread input, an undriven output, a sig read with no driver, a latch from an `if` without `else`, read-before-write
- **Clean fixtures** (`test_data/check/ok/`): globals with enums, structs and consts used across files; parameterized modules; instance arrays; nested connection blocks; repeat loops. All produce an empty stream.
- **Elaboration**:
  - `module child #(W = 8)` declares `sig a[W]` and reads `a[5]`. With `//- top:` set, `top` instantiates `child c(#W(4))`. The result is one bounds error with the note ``in instance `top.c` (W = 4)``. The generic check, with W = 8, reports nothing.
  - Mutual instantiation `a` → `b` → `a` reports an instantiation loop.
- **Unified stream** (`tests/stream.rs`):
  - A file with both a syntax error and a semantic error yields one sorted stream.
  - The ordering is stable across runs.
  - Duplicates from the generic and elaborated checks are merged.
- **Corpus** (`tests/corpus.rs`), with `xilinx.luc` stubs supplied:
  - all of `library/components/**` as one project produces zero errors
  - each `library/projects/Lucid/<name>/source` together with the components, with `top = alchitry_top`, produces zero errors
  - warnings are allowed and are snapshotted as counts per project
- **Incrementality** (`tests/incremental.rs`), using salsa's `WillExecute` events:
  - Editing a statement inside module A's always block re-executes `check_module(A)` but not `check_module(B)`, even when B instantiates A.
  - Adding a blank line above module B doesn't re-run `module_signature(B)`.
- **CLI**: `cargo run -p alchitry_cli -- check "crates/lucid_syntax/test_data/corpus/library/components" --extern "crates/lucid_analysis/test_data/externs/xilinx.luc"` exits with code 0. On an err fixture, it prints `path:line:col: error[L....]: ...` and exits with code 1.

### Edge Cases
- Cascade suppression:
  - an `ERROR` node inside an expression produces only the syntax error
  - an unknown signal is reported once, even if it is used in 5 expressions
  - an unknown module produces only one error, with none for its connections
- A param without a default and without an instantiation: the generic check doesn't report false width errors.
- An empty file, a file with only a global, and a project with no modules.
- Huge literals (a 1000-bit HEX value), a zero-width array, and negative repeat counts.
- A test-only function such as `$tick()` reports "unsupported".
- Robustness: every prefix truncation of several corpus files, run through `project_diagnostics`, doesn't panic.

### Test Changes
- New in `crates/alchitry_diagnostics`: unit tests for `LineIndex` (UTF-8/UTF-16, CRLF), `sort_and_dedup` and the renderers.
- New in `crates/lucid_analysis`: `tests/{value,check_snapshots,corpus,incremental,stream}.rs` and `insta` snapshots.
- `lucid_syntax` tests are unchanged.

# Delivery Steps

### ✓ Step 1: Diagnostics crate, salsa database skeleton and unified syntax stream
`alchitry check <paths>` prints the unified stream (syntax errors only, for now) from a salsa-backed `AnalysisDatabase`.

- Add workspace dependencies `salsa = "0.28"`, `num-bigint`, `num-traits` and `text-size`.
- Create `crates/alchitry_diagnostics`:
  - `Diagnostic`, `Severity`, `Label`, `Origin`, `FileId`, and `sort_and_dedup`
  - `LineIndex`, with UTF-8 and UTF-16 columns
  - `render_short` and `render_rich`
  - unit tests
- Create `crates/lucid_analysis`:
  - `db.rs`: `Db`, `AnalysisDatabase`, the `SourceFile`/`Project`/`ExternalModule` inputs, and the `Diagnostics` accumulator
  - `codes.rs` with `L0001`–`L0003`
  - `parse_file`, with `SyntaxError` converted to `Diagnostic`
  - `project_diagnostics` and `file_diagnostics`
- Add `tests/stream.rs` (ordering, dedup) and the `check_snapshots.rs` harness, which supports `//- file:` and `//- top:` directives.
- Add `alchitry check <paths...> [--top] [--extern] [--format]` to `alchitry_cli`, plus exit codes. Switch `parse` to `LineIndex`.

### ✓ Step 2: Value and width model with the constant expression evaluator
Any Lucid expression over constants evaluates to an `ExprInfo` whose width, value and constness match Alchitry Labs.

- Implement `value/`:
  - `Bit`, `BitList` (4-state, `num-bigint` arithmetic), `Value`, `Width`, `Constness`
  - the `SignalWidth.kt` helpers: compatible, can-assign, will-truncate, merge, select
- Implement `eval/expr.rs` according to the width table:
  - literals
  - prefix, binary and ternary expressions
  - concat, dup and array builder
  - struct constants
  - poison propagation
  - dimension, constness and number diagnostics through an emit sink
- Implement `eval/functions.rs` with every non-test built-in and its argument rules. Test-only built-ins report "unsupported".
- Implement `eval/selection.rs`: bit and array selection, plus the bounds checks.
- Add `tests/value.rs` tables, plus evaluator tests that parse standalone expressions against a small in-memory test scope (named constants and signals of given widths). The `.luc` fixtures for these categories come in Steps 3–4, once scopes exist.

### ✓ Step 3: Project index, globals, module signatures and name resolution
Cross-file names resolve, and the naming, duplicate and resolution diagnostics appear in the stream.

- Implement `index.rs` (`project_index`, covering `files`, `extern_files` and `externals`, with project-wide duplicates) and `names.rs` (naming predicates).
- Implement `global.rs`: `global_scope`, with consts, enums plus `WIDTH`, and structs.
- Implement `signature.rs`:
  - `module_signature`, position-independent: params, defaults, constraint presence, ports with `WidthExpr`
  - header naming and duplicate checks
  - default-vs-constraint checks
  - `default_env` and `module_interface`
  - loading header-only extern stubs
- Implement `scope.rs` with the lookup order (locals, params, ports, globals), member access and the struct-member path.
- Add `err/{naming,duplicates,resolution,parameters,constants}` fixtures and multi-file `ok` fixtures. Global-const fixtures exercise the Step 2 evaluator end to end.
- Add `tests/incremental.rs`, case 1: a blank line above a module doesn't re-run its `module_signature`.

### ✓ Step 4: Module body checking: declarations, expressions and always blocks
`check_module(module, default_env)` reports every declaration, width, bounds and statement diagnostic in the Check Catalogue.

- `check/decls.rs`:
  - `const` (must be constant, plus the width hint)
  - `sig` (init width and truncation)
  - `enum` and `struct` declarations
  - array-size rules
- `check/stmts.rs`:
  - assignments (writability, width compatibility and truncation, a single always-block driver)
  - if conditions
  - `case`: simple value, constant conditions, duplicates, too-wide values, `CASE_JUNK`
  - `repeat` (1–4 arguments, count and step rules, loop variable scope)
  - function statements
- Record reads and writes in `ModuleFacts` for the driver analysis.
- Add `err/{statements,declarations,widths,bounds,functions}` fixtures and `ok` fixtures.

### ✓ Step 5: Instances, parameters, dffs, externals and elaboration
Instantiations are fully checked, and with a `top` set, every instance is re-checked with its concrete parameters.

- `check/instances.rs`:
  - connection merging from `AssignBlock`/`ConList` and `InstCons`
  - missing or unknown ports and params, duplicate assignments
  - direct output connections and inout rules
  - port width match
  - instance-array dimensions and uniform widths
  - param constraint evaluation with concrete values
- `check/dff.rs`: `clk`/`rst`/`arst` rules, `INIT` and unknown connections.
- External modules (`ExternalModule` and stub files) take part through `ModuleRef` and `module_interface`. Their bodies are never checked.
- `elaborate.rs`:
  - the instance tree with interned `ParamEnv`s
  - loop detection
  - a `check_module` call for each distinct `(module, env)`
  - instance-path notes, and dedup against generic diagnostics in `project_diagnostics`
- Add `err/{instances,dff,elaboration}` fixtures, including the `top.c (W = 4)` bounds case and an instantiation loop.

### ✓ Step 6: Driver and usage analysis, corpus parity and incrementality
The full catalogue is implemented, and the whole vendored corpus checks with zero errors.

- `check/drivers.rs` (`module_drivers`):
  - port, const, sig, dff and instance-port read/driven/connected warnings and errors
  - a path-sensitive latch analysis per always block
  - read-before-write detection
  - conservative handling of dynamic indices
- Add `test_data/externs/xilinx.luc` with stubs for `clk_wiz_0`, `clk_wiz_hd`, `mig_7series_0`, `ibufds`, `obufds` and `idelayctrl`, matching how the corpus uses them.
- Add `tests/corpus.rs`:
  - the components project produces zero errors
  - each example project (`top = alchitry_top`) produces zero errors
  - warning counts are snapshotted
  - truncation robustness
- Fix parity issues the corpus reveals, checking each against the Kotlin source at `c1524e1`.
- Add `err/drivers` fixtures.
- Complete `tests/incremental.rs`: an edit to module A's body doesn't re-execute `check_module(B)`.
- Smoke-test the CLI on the corpus and on an err fixture.

### ✓ Step 7: SystemVerilog adapter foundation and parsing pipeline
Add the isolated `sv_adapter` crate and get in-memory SV input through preprocessing, parsing, lowering and default elaboration without exposing `astli` types publicly.

- Add workspace dependency `astli = "0.10"` and set `rust-version = "1.92"` (the active toolchain is 1.100.1).
- Create `crates/sv_adapter` with `SvSource`, `SvOptions`, `SvAnalysis`, and the documented public SV module/interface data models.
- Implement an overlay preprocessor reader that serves project sources and headers from memory, then falls back to disk.
- Implement the `astli` pipeline: preprocess, expand, `parse_expanded`, lower, construct `Design`, and run `Elaboration::new` at defaults.
- Add `debug_tree(path, text)` and a `catch_unwind` boundary that converts an astli panic into an internal SV diagnostic.

### ✓ Step 8: SV diagnostics, lint and source mapping
SystemVerilog parser, preprocessor, semantic and lint findings convert to the shared diagnostic model with originating file locations.

- Run `check()` per file and raw `SyntaxTree` linting; configure the lowrisc lint group as Allow while retaining correctness and suspicious checks.
- Map astli codes, severities, spans, labels and help into `Diagnostic`; map Note to Info and set `Origin::SystemVerilog`.
- Use `origins.reported_at(span)` for source identity, falling back to the include site for header locations and safely handling external spans.
- Filter `unknown-definition` diagnostics for names in `SvOptions::known_modules` so SV can instantiate Lucid modules.
- Test syntax errors/ranges, unknown ports/definitions, missing includes, in-memory header includes, macro location mapping, known-module suppression, and lint switches.

### ✓ Step 9: SV module interfaces and vendored corpus
SV module declarations yield external interfaces for Lucid checks, and representative upstream files parse/check without errors.

- Extract ANSI and non-ANSI ports, direction, signedness, packed/unpacked widths, params/defaults, localparams and parameter-dependent width flags.
- Treat non-ANSI ports with unknown direction as InOut/Unknown and skip interface ports.
- Add interface extraction tests, including parameter references in dimensions.
- Vendor the 10 upstream `.v` components from commit `c1524e1` with a provenance `SOURCE.md`, plus hand-written `unisim_stubs.v` for their Xilinx primitives.
- Ensure every vendored source analyzes with zero errors.

### ✓ Step 10: Mixed-language project host and Lucid external bridge
The `alchitry_project` crate owns mixed source inputs, combines diagnostics, and incrementally refreshes Lucid external interfaces from SV analysis.

- Create `crates/alchitry_project` with a `Workspace` that adds/updates/removes source or extern files by path and extension, sets the top, provides `diagnostics()` and retrieves files by `FileId`.
- Combine Lucid, SV and bridge diagnostics and run the shared deterministic `sort_and_dedup`.
- Re-run SV analysis only when SV text changes; convert `SvModule` params/ports/types to Lucid `ModuleInterface` and reuse external Salsa inputs by module name, calling setters only when values change.
- Extend `ExternalModule` with optional source location and use it for duplicate-module diagnostics; update constructor call sites.
- Add mixed tests for Lucid-to-SV width/unknown-port checks, param-dependent unknown widths, cross-language duplicate labels, SV instantiating Lucid, origin ordering, and SV edits updating Lucid diagnostics.

### ✓ Step 11: Mixed CLI and end-to-end verification
`alchitry check` accepts mixed-language projects, and integrated checks cover a clean corpus and rendered diagnostics.

- Update `alchitry_cli check` to collect `.luc`, `.sv`, `.v`, `.svh` and `.vh` through `Workspace`; add `--no-lint`.
- Dispatch `alchitry parse` for `.sv` and `.v` through `sv_adapter::debug_tree`.
- Add the mixed-corpus test (Lucid components, vendored `.v`, reduced Vivado-IP stubs) and require zero errors.
- Smoke-test mixed CLI diagnostics in rich format and rerun workspace tests and clippy.

## LSP, formatting and rename

### ✓ Step 12: SystemVerilog occurrences and formatting
The SV adapter exposes renameable symbol occurrences and a safe formatting wrapper without leaking `astli` types.

- Extend `SvAnalysis` with `SvOccurrence` entries keyed as module, port, parameter, or local declaration symbols using `astli::sema::Sites`.
- Keep only occurrences whose spans resolve to workspace sources and whose source text matches the symbol name.
- Add `format(path, text)` through `astli::fmt::format`.
- Test module/port/local/formal occurrences and formatter success/refusal.

### ✓ Step 13: Lucid formatting
The Lucid formatter follows Labs indentation and spacing conventions while preserving all non-trivia token text.

- Add `crates/lucid_syntax/src/format.rs` with four-space indentation for modules, globals, assignment blocks, lists, parens, cases, and statement blocks.
- Normalize semicolon/newline behavior, LF newlines, trailing whitespace, and spacing while preserving comments and strings.
- Return the input unchanged on syntax errors or if formatting changes the non-trivia token stream beyond permitted semicolon removal.
- Test indentation cases, spacing, idempotence, and lossless non-trivia corpus formatting.

### ✓ Step 14: Cross-language symbol index and workspace operations
`Workspace` resolves Lucid and SV occurrences into shared keys and provides definition, references, rename, and formatting operations.

- Add the Lucid occurrence index in `alchitry_project`, covering local scopes, repeat variables, globals, modules, ports and parameters.
- Add shared `SymbolKey` values and `Workspace::{occurrence_at, references, definition, rename, format}`.
- Validate rename identifiers in the source language; handle shared assign-block port names only when every nested instance agrees.
- Exclude external declarations and unmatched macro-generated sites.
- Test Lucid local/port/module changes, cross-language rename, scoping, shared assign blocks, invalid names, definitions and references.

### ✓ Step 15: LSP server and CLI
The stdio LSP publishes mixed diagnostics and serves document formatting, rename, definition, references, and highlights.

- Add `alchitry_lsp` with full-document sync, workspace scanning, configuration, file-watch handling, and diagnostics refresh/clearing.
- Implement formatting, prepare-rename, rename, definition, references, and document-highlight requests with UTF-16 positions.
- Add `alchitry lsp` and an in-memory LSP integration test covering initialization, open diagnostics, formatting and rename.

### ✓ Step 16: VS Code extension and end-to-end verification
The extension launches the server and supports opening, checking, formatting and renaming Lucid and SystemVerilog projects.

- Add `editors/vscode` metadata, language configuration, Lucid TextMate grammar, client, launch configuration and usage instructions.
- Build the extension with `npm install && npm run compile` when network access permits.
- Run workspace tests and Clippy; document the VS Code F5/vsix testing flow.

## Project files and constraints

### ✓ Step 17: ACF syntax crate
Add a lossless, error-tolerant parser and formatter for Alchitry Constraint Files.

- Create `crates/acf_syntax` with a Logos lexer, Rowan event parser, typed AST, and formatter.
- Match `Acf.g4` token behavior, including the `native { ... }` block and frequency-unit/name precedence.
- Add recovery, snapshots, lexer tests, lossless parsing and truncation robustness tests.
- Vendor the upstream `.acf` corpus with provenance and require zero syntax errors.

### ✓ Step 18: Board definitions and pinout tables
Represent supported boards, FPGA parts, converters and IO standards independently of constraint syntax.

- Create `crates/alchitry_boards` with the eight board definitions and case-insensitive aliases.
- Port converter pin tables and Artix7/Ice40 IO-standard capabilities from the pinned Labs source, with provenance.
- Add table-count and spot-check tests for aliases, converter mappings, banks and IO standards.

### ✓ Step 19: Format-neutral constraint model and ACF checks
Parse ACF into a reusable constraint model and check attributes, pin assignments and top-level coverage.

- Create `crates/alchitry_constraints` with `ConstraintSet`, `TopPorts`, selectors, pin attributes and native blocks.
- Implement ACF attribute/pin/converter/direction/bank checks, port resolution and native substitutions.
- Add the future native-format parser extension point; `.xdc`, `.pcf` and `.sdc` currently emit a not-checked info diagnostic.
- Add fixtures for each check and coverage behavior, including MIG exemptions and partial coverage.

### ✓ Step 20: Embedded and user component library
Make built-in and user-provided components discoverable for project loading and virtual documents.

- Create `crates/alchitry_library`, embed the pinned built-in component tree and preserve source text verbatim.
- Implement component lookup, listing, filename normalization, metadata parsing and user-directory precedence.
- Test embedded inventory, metadata and user component resolution.

### ✓ Step 21: V2 project loading and mixed workspace integration
Load `.alp` JSON projects into the existing workspace, resolve source/component/IP files and connect board/top constraints.

- Add `.alp` model and diagnostics with useful source ranges; ignore V1 XML.
- Add project loading, board/top selection, component libraries, top interface extraction and ACF/native constraint diagnostics.
- Add ACF symbol occurrences, formatting, definitions and rename behavior; make library files read-only.
- Vendor Labs V2 project fixtures and test resolution, error ranges, constraints, and project diagnostics.

### ✓ Step 22: CLI, LSP and VS Code project workflows
Expose `.alp`, ACF and component-library functionality through the existing tools.

- Add CLI project inspection and `.alp`/directory checking with board and component-directory options; dispatch ACF parsing.
- Add LSP project discovery/reload, project info and component-source requests, virtual component documents, and ACF formatting/navigation/rename.
- Add VS Code ACF grammar, project auto-detection/open command, project tree and board/project status UI.
- Run targeted integration tests, workspace tests and Clippy; compile and package the extension where available.

### ✓ Step 23: IP-core project model, metadata and navigation
IP cores have a coherent project representation, their stubs are navigable and read-only, and VS Code presents them under one dedicated tree section.

- Add `FileRole::IpStub`, IP-core information from `.alp`, XCI metadata parsing, simulation-source discovery, missing-file and part-mismatch diagnostics, and `Workspace::build_inputs()`.
- Update LSP project information and VS Code tree grouping/navigation so IP stubs are not listed as external interfaces; support Ctrl+Click from a core instance to its stub.
- Add project, XCI, navigation, read-only and tree-shape tests using a small GPU-style project fixture.

### ! Step 24: Lucid-to-SystemVerilog translation and constraint export
Generic parameterized Lucid modules translate to SystemVerilog with a stable Lucid↔SV name map, and format-neutral constraints export to vendor formats.

- Add `module_types` and expression recording to `lucid_analysis`, including generic unknown-parameter handling and tests for expression/type coverage.
- Add `lucid_sv` with Labs-style names, symbolic widths, expression/module/global translation, name-map serialization, diagnostics, corpus translation checks, SV re-analysis and differential width/name-map tests.
- Add ACF `to_xdc`, `to_pcf` and `to_sdc` exports and fixture comparisons; add board toolchain/device metadata needed by builders.

### ✓ Step 25: Vivado/iCEcube2 build pipeline and editor workflows
`alchitry build` prepares and runs supported vendor flows, streams output through the LSP, and is exposed by VS Code.

- Add `alchitry_build` with validation, safe build-directory preparation, source/constraint staging, Vivado and iCEcube2 scripts/processes, cancellation, and timing-summary parsing.
- Add CLI `translate` and `build`, LSP build/output/finished/cancel requests, VS Code build/cancel commands and tool-path settings, and documentation.
- Test script generation and timing parsers; run workspace tests, Clippy, extension compile/package, CLI smoke tests, and vendor-tool builds only in scratch copies where the installed tools are available.