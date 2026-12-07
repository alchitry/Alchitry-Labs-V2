# Alchitry Core Goals

* Create a Lucid V2 LSP that replaces the Lucid parser in Alchitry Labs V2
  * This will eventually replace all non-gui functions in Alchitry Labs including building, loading, simulating, and debugging.
* Support other IDEs like VS Code
* Support real time error checking with rich error messages
* Interoperable with SystemVerilog in both simulation and also provides SystemVerilog parsing/error messages
* Supports code formatting
* Allows for code modification
  * Refactoring (minimally renaming signals/modules)
  * Debug signal extraction (route debug signal to top level automatically)
* Fast simulation of both Lucid and SystemVerilog code via Python
  * Lucid test benches are removed and replaced by Python harness

## Parser

The Lucid parser should be custom Rust code using `logos` and `rowan` for the lexer and CST.

The SystemVerilog parser should rely on `astli` using a through a narrow adapter to allow it to be swapped out in the future if needed.

The Lucid parser should use the [LucidV2 ANTLR grammar](https://raw.githubusercontent.com/alchitry/Alchitry-Labs-V2/refs/heads/master/src/main/kotlin/com/alchitry/labs2/parsers/grammar/Lucid.g4) as reference. 

In general the [Alchitry Labs V2 Source](https://github.com/alchitry/Alchitry-Labs-V2) should be used as reference.

## Steps

1. Implement a Lucid parser with syntax parity with the current ANTLR grammar.
2. Implement Lucid error checking (expression widths, unused signals, multiple drivers, etc.)
3. Add support for SystemVerilog error reporting and parsing
4. Expose everything via an LSP
   1. Include support for formatting SystemVerilog and Lucid
   2. Include support for signal and module renaming
5. Add support for .acf (Alchitry Constraint File) files.
   1. Should build a map of the parsed constraints and compare them to the top level module if a full project is opened.
   2. The parser should be in its own crate similar to the Lucid parser.
   3. The LSP should support constraint file parsing.
6. Add support for opening .alp (Alchitry Labs Project) files. See [Alchitry Labs V2 Source](https://github.com/alchitry/Alchitry-Labs-V2/tree/master/src/main/kotlin/com/alchitry/labs2/project) for reference.
   1. Only V2 JSON files need to be supported. (V1 XML can be ignored)
   2. Projects should be able to be opened via the VS Code extension.
7. Implement a Lucid to SystemVerilog translator using the current Alchitry Labs V2 code as reference.
   1. This will need to create a map of the translated names so the SystemVerilog names can be mapped back to their Lucid origins.
   2. It should create a `build` directory similar to the current Alchitry Labs V2 code with `source` and `constraint` directories.
8. Add support for Python testbenches and simulation
   1. It may be a custom simulator or rely on a SystemVerilog simulator to simulate the translated code
   2. Simulation needs to support interactive simulators like the current Lucid simulator and virtual Io board
9. Create a GUI using `gpui-kit` that matches the current Alchitry Labs V2 IDE.
   1. This should have drag and droppable tabs.
   2. A full code editor with syntax highlighting and autocomplete.
   3. Git integration
10. Add support for debugging
    1. This requires providing a netlist that the user can select signals from. These signals are then routed to the top-level module and into a special debug core that is added.
    2. The debug core isn't ready yet so for now just route the signals to the top level module.