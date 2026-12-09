---
sessionId: session-261204-082050-1kuz
---

# Requirements

### Overview & Goals
This covers step 10 of `../goals.md`: simulation with Python testbenches, plus SystemVerilog testbenches.

- **Simulated code:** the fully translated design (`lucid_sv` output plus project `.v`/`.sv`, component Verilog, primitive sim models and IP-core sim netlists).
- **Engine:** [cocotb](https://www.cocotb.org) for Python tests. SV testbenches are run directly. `marlin` is no longer used.
- **Simulators:** **Icarus is the default everywhere** (Python tests, SV testbenches and the interactive board) because it needs no C++ compiler. **Verilator is opt-in**: it can be selected per run, per test or (later) by a GUI toggle, and it is only offered when a system C++20 compiler and `make` are detected.
- **Bundled tools:** a pinned [OSS CAD Suite](https://github.com/YosysHQ/oss-cad-suite-build) release, trimmed automatically by deleting what isn't needed (no custom builds). Two profiles are kept:
  - `sim`: Icarus, Verilator, Python 3.11, cocotb
  - `ice40`: the tools needed to build for the Alchitry Cu (yosys with the slang plugin, yosys-abc, `nextpnr-ice40`, icepack, icetime with the HX8K data)
  - No compiler or `make` is shipped.
- **Tool management:** a dedicated `alchitry_toolchain` crate installs, verifies, trims, updates and switches between OSS CAD versions. Alchitry Labs (GPUI) will drive updates through its API. It supports both distribution models you're still deciding between: shipping a default version with the binary, or downloading on first use.
- **Compatibility:** the new interface does not follow the old Lucid simulator or Lucid testbenches (both are being replaced).
- **Platforms:** Windows x64, Linux x64, Linux arm64 and macOS arm64 are all supported and verified in CI. The pinned OSS CAD release is a `.tgz` with a published sha256 for each platform. Windows also gets a pinned standalone CPython plus the official cocotb wheel, because its OSS CAD build ships no cocotb (see Technical Design).

The outcome:
- `alchitry sim` runs cocotb Python tests and SV testbenches. It reports pass/fail and writes an FST waveform of every signal, internal ones included, for a future waveform viewer.
- `alchitry toolchain` (and the crate API behind it) shows, installs, updates and switches the OSS tools.
- A Rust-only interactive engine (a virtual Alchitry board with an Io board) is ready for the GPUI step and runs on Icarus or Verilator.

### Scope
**In scope**
- `alchitry_toolchain` crate: a release catalog (pinned default plus newer OSS CAD releases), side-by-side versioned installs with an active version, download with progress and cancel, sha256 verification, trimming by profile, smoke tests, rollback, removal, and C++ compiler detection for Verilator.
- `cargo xtask toolchain` (dev install into `target/toolchain`) and `cargo xtask dist --toolchain bundled|none`, both thin wrappers over the crate.
- Four host platforms: `x86_64-pc-windows-msvc`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin`. Each has its own archive pin, binary-format handling for trimming (PE, ELF, Mach-O), tool layout, store location, and process-tree cancellation.
- A GitHub Actions matrix (`.github/workflows/ci.yml`) that installs the real trimmed toolchain and runs the toolchain, simulation and Cu-build smoke tests on all four platforms.
- `alchitry toolchain status|install|update|use|remove` CLI.
- Making the translator's output compile on Icarus (the streaming operator used for `$reverse`).
- `alchitry_sim` (Rust):
  - staging for simulation
  - a JSON **sim manifest**: the contract between Rust and Python
  - the Python test driver
  - the SV testbench runner
  - JSON test reports
  - the interactive board engine
- The pure-Python `alchitry` package: Lucid-aware helpers on top of cocotb, plus a runner that collects, groups, builds and runs tests. Its layout (`pyproject.toml`) is ready to become a wheel later.
- An `alchitry sim` CLI with test selection, simulator and trace options, and a JSON report.
- A `$is_sim()` → `1` translation option, and test-file roles in `.alp`/`Workspace`.

**Out of scope**
- Lucid-named access to internal signals. Testbenches use Lucid names for top-module ports only. Internal signals are still reachable during simulation under their SV names (Icarus exposes the whole hierarchy over VPI; cocotb's Verilator flow builds with `--public-flat-rw`), and they are all in the waveform.
- A waveform viewer.
- Board UI, and exposing the interactive engine over the LSP or CLI (GPUI step).
- VS Code test integration.
- macOS x64 (Intel) and Windows arm64. OSS CAD publishes darwin-x64, so it can be added to `toolchain.toml` later, but it isn't pinned or tested.
- cocotb with Verilator on Windows. cocotb doesn't support that combination, so it is reported as `Errored` with the reason. Icarus works on Windows, and Verilator SV benches and the interactive engine work there if a MinGW-w64 `g++` and `make` are found.
- Code signing or notarizing the `dist` archives.
- An open-source Cu build flow in `alchitry_build` (yosys/nextpnr). This step only keeps and smoke-tests those tools in the `ice40` profile.
- The GPUI update UI and toggle. This step provides the APIs they call.
- Deciding between bundled and first-use download. Both are supported; `dist` builds either layout.
- Clock-generating primitives and IP (PLLE2/MMCME2, `clk_wiz`, MIG). These are reported clearly as unsupported.
- PyO3 bindings, publishing the wheel, and the `alchitry.project`/`alchitry.build` Python APIs. The sim manifest boundary means these can be added later without changing the runner.
- Non-integer parameter overrides for test targets (array or struct values). These are rejected with a clear error.
- 4-state (x/z) values on Verilator, which is 2-state. Icarus, the default, is 4-state.

### What a Python testbench looks like
Tests are ordinary **cocotb 2.x** tests (`@cocotb.test()`, `Clock`, `RisingEdge`, `ClockCycles`, `start_soon`, `with_timeout`, `@cocotb.parametrize`), so cocotb's documentation and ecosystem apply directly. The `alchitry` package adds three things:
- `@alchitry.target(module, **params)` picks which module (and which parameter values) the test simulates. Without it, the project's top module is used.
- `alchitry.lucid(dut)` returns a view of the ports under their **Lucid names**, with Lucid-style array and struct indexing on top of the packed SV ports.
- Small helpers: `alchitry.clock(signal, "100MHz")` and `alchitry.reset(signal, cycles=..., active_low=...)`.

**1. Clock, reset and a check** (`tests/test_counter.py`, testing the library `counter` component directly with parameters):
```python
import cocotb
from cocotb.triggers import ClockCycles, RisingEdge
import alchitry

@alchitry.target("counter", SIZE=4, DIV=0)
@cocotb.test()
async def counts_and_wraps(dut):
    alchitry.clock(dut.clk, "100MHz")          # wraps cocotb.clock.Clock(...).start()
    dut.rst.value = 1
    await ClockCycles(dut.clk, 2)
    dut.rst.value = 0
    await ClockCycles(dut.clk, 15)
    assert dut.value.value == 15
    await RisingEdge(dut.clk)
    assert dut.value.value == 0, "4-bit counter should wrap"
```

**2. Concurrent driver and monitor.** A Lucid port named with a Python keyword, such as `in`, is reached as `io.in_`:
```python
from cocotb.triggers import Event, FallingEdge, Timer, with_timeout

@alchitry.target("edge_detector", RISE=1, FALL=0)
@cocotb.test(timeout_time=10, timeout_unit="us")
async def pulses_once_per_rise(dut):
    io = alchitry.lucid(dut)
    alchitry.clock(io.clk, "100MHz")
    seen, done = [], Event()

    async def monitor():
        while not done.is_set():
            await FallingEdge(io.clk)
            seen.append(int(io.out.value))

    cocotb.start_soon(monitor())
    for level in [0, 1, 1, 0, 1]:
        io.in_.value = level
        await ClockCycles(io.clk, 1)
    done.set()
    await with_timeout(Timer(50, "ns"), 1, "us")
    assert sum(seen) == 2
```

**3. The whole project, with arrays and parametrized cases** (no `target`, so the project's top module is used):
```python
@cocotb.test()
@cocotb.parametrize(button=[0, 2, 4])
async def button_lights_led(dut, button):
    io = alchitry.lucid(dut)
    alchitry.clock(io.clk, "100MHz")
    await alchitry.reset(io.rst_n, cycles=4, active_low=True, clock=io.clk)
    io.io_button[button].value = 1          # one element of input io_button[5]
    await ClockCycles(io.clk, 2)
    assert io.led[button + 3].value == 1    # led = c{3b0, io_button}
    assert len(io.io_led) == 3              # io_led[3][8]
    dut._log.info(f"io_led[0] = {int(io.io_led[0].value):#x}")
    # Internal signals are available under their SV names, e.g. dut.ctr.D_ctr_q
```

**Semantics:**
- **Scheduling, triggers, timeouts and failures** are cocotb's. A failing `assert` or an exception fails the test and is reported with the Python traceback.
- **Lucid views:**
  - `io.x[i]`, `io.x[i][j]` and `io.s.member` resolve to bit ranges of the packed port, using the port shapes that the Rust side writes to the sim manifest.
  - Writing a sub-element is a read-modify-write of the whole port.
  - Writing an output, or writing a value wider than the target, raises an error.
  - Signedness follows the Lucid declaration (`.value.to_signed()` is applied for signed ports).
- **Targets:** tests in one file that share the same `(module, params)` are built once and run together. Parameter values are checked against the Lucid parameter constraints before anything is built.

### What an SV testbench looks like
Any `.sv` test file whose top module has no ports. By default it runs through Icarus (`iverilog -g2012` + `vvp`), with no compiler needed. `--simulator verilator` compiles it with `--binary --timing --assert` using the system C++ compiler. Lucid modules are instantiated by their Lucid module names (the translator keeps them), with parameters by name:
```systemverilog
module counter_tb;
    logic clk = 0, rst = 1;
    logic [3:0] value;
    counter #(.SIZE(4), .DIV(0)) dut (.clk(clk), .rst(rst), .value(value));
    always #5 clk = ~clk;
    initial begin
        repeat (2) @(posedge clk);
        rst = 0;
        repeat (15) @(posedge clk);
        assert (value == 15) else $error("value = %0d", value);
        $finish;
    end
endmodule
```
A testbench passes when it reaches `$finish` with no `$error`/`$fatal`/assertion failure and exits with status 0. Its output is captured. Each testbench file is reported as one test.

### User Stories
- As a Lucid developer, I want to write cocotb tests against my modules and run `alchitry sim project.alp`, without installing Verilator, a compiler, Python or cocotb.
- As an SV user, I want to run classic SV testbenches against translated Lucid modules with the same command.
- As a developer debugging a failure, I want a waveform of every signal, internal ones included, written for each test.
- As the GPUI step, I want a Rust API that runs the design in real time on a virtual board (LEDs, reset, Io buttons, DIP switches, 7-segment display) and gives me state snapshots.
- As a future wheel user, I want to `pip install alchitry` and run the same tests from my own Python with cocotb, and later load and build projects, without a rewrite.
- As an Alchitry Labs user, I want to see which OSS tool version I have, update it from inside Labs, and roll back if the new one breaks something.
- As a user with a C++ compiler, I want to switch to Verilator for faster simulation; without one, I want a clear message instead of a broken build.

### Functional Requirements
- **CLI:** `alchitry sim <project.alp | paths...> [TESTS...] [-k <pattern>] [--simulator icarus|verilator] [--trace fst|vcd|none] [--out <dir>] [--jobs N] [--report <file.json>]`.
  - If no toolchain is installed, it fails with a message pointing to `alchitry toolchain install`. It never downloads on its own; first-use download is a GUI decision made through the crate API.
  - Test files come from the `.alp` `testFiles` list (a new optional key; see Technical Design) or from the paths given.
  - It runs the Lucid/SV error check first and refuses to simulate if there are errors.
  - It prints a pytest-like summary per test and per file, plus failure tracebacks or SV output.
  - The exit code is 1 if any test fails or errors.
- **Simulator selection**, highest priority first: `--simulator` → `@alchitry.target(..., simulator=...)` → `SimOptions.default_simulator` (the future GUI toggle) → Icarus. Choosing Verilator without a detected C++20 compiler and `make` reports each affected test as `Errored` with the reason and how to fix it (install g++/clang++ and make, or set `ALCHITRY_CXX`).
- **Targets:** any module in the project can be a test target. Integer parameters are passed as `-G` overrides. Values that violate a constraint, a missing required parameter, or a non-integer value make the test `Errored` before building.
- **Ports:** every top port is reachable by its Lucid name through `alchitry.lucid(dut)`, and Python keywords also get a trailing `_` alias. Top-level `inout` ports report a clear error.
- **Builds:** cocotb build directories are cached by a hash of (sources, target, params, simulator, trace mode), so re-running an unchanged test doesn't recompile.
- **Waveforms:** written per build group to `<out>/waves/<file>/<group>.fst` (Icarus writes FST with `vvp -fst`; Verilator with `--trace-fst`). They contain every signal, under SV names. The `name_map.json` next to them maps them back to Lucid.
- **Report:** `TestReport` JSON (name, file, status, message, traceback location, simulated time, wall time, waveform path) is written for future GUI and IDE consumers.
- **Interactive engine** (Rust only):
  - It binds board pins to top ports through the project's ACF constraints (clock, reset, LEDs, and Io V1/V2 buttons, DIP switches, LEDs and 7-segment display).
  - It runs at a target clock rate on a worker thread and supports pause, resume, restart and rate changes.
  - It runs on Icarus by default and on Verilator when selected and a compiler is available.
  - It accepts input changes and reports LED duty cycles plus the achieved rate.
- **Toolchain management (`alchitry_toolchain`, exposed by `alchitry toolchain`):**
  - `status`: the installed versions, which one is active, their profiles and sizes, whether Verilator is usable (compiler found or not), and whether an update is available.
  - `install [--release <date>] [--profile sim,ice40]`: installs side by side. It downloads with progress, checks the sha256, trims, smoke-tests, and only then activates the new version. A failed or cancelled install leaves the active one untouched.
  - `update [--check]`: looks for a newer release, either the pinned one in a newer `alchitry` or the latest OSS CAD nightly, and installs it.
  - `use <id>` switches the active version (rollback). `remove <id>` deletes a user install; the bundled and active installs can't be removed.
  - `ALCHITRY_TOOLCHAIN` overrides everything with a specific directory.
- **Distribution:** `cargo xtask dist --toolchain bundled` ships a read-only default version next to the binary. `--toolchain none` ships the binary alone, so tools are installed on first use. Locating works the same either way.
- **Dev:** `cargo xtask toolchain [--release <date>] [--profile ...]` installs into `target/toolchain` using the same crate code.

### Non-Functional Requirements
- **Trimming is automatic and uses only the official release archive** (no custom builds). It runs at install time inside the crate, so runtime updates are trimmed the same way as dev installs:
  - Profile keep-lists in the embedded `toolchain.toml` select the needed executables and data.
  - Shared libraries are kept by following ELF `DT_NEEDED`, Mach-O load commands and PE import tables from everything kept.
  - Unused Python packages and stdlib parts are dropped.
- **Size:** the full linux-x64 release is 672 MB compressed / 2.3 GB extracted.
  - `nextpnr-ice40` is a single 237 MB binary with every iCE40 chip database built in, so deleting files can't shrink it. It compresses to 33 MB with xz.
  - yosys, yosys-abc and the slang plugin are 80 MB raw / 22 MB xz.
  - The size report is checked against a per-profile budget in `toolchain.toml`. Measured sizes are recorded in the first delivery step.
- With Icarus, nothing outside the toolchain is needed at runtime except the OS C runtime (glibc on Linux, libSystem on macOS, UCRT on Windows, which ships with Windows 10+). Verilator additionally needs a system C++20 compiler and `make`; on Windows that means MinGW-w64 (MSYS2 or w64devkit), because Verilator's makefiles don't support MSVC. The binary finds its tools without any configuration.
- The same commands, report format and Python API on all four platforms. Paths with spaces and non-ASCII characters work everywhere, and the store path stays short enough for Windows `MAX_PATH` (the longest archive entry is 145 characters).
- A crash or hang in a simulation never takes down the host process (the future GPUI). Every simulator runs as a child process.
- All new crates use edition 2024, and builds stay offline once the toolchain has been fetched.

# Technical Design

### Current Implementation
- **`lucid_sv::translate(db, project) -> Translation { files, name_map, diagnostics }`** (`crates/lucid_sv/src/{lib,translate}.rs`).
  - Module and parameter names are kept. Every array dimension is packed (`logic [2:0][7:0] io_led`).
  - `$is_sim()` is emitted as `1'b0` (`translate.rs` `function()`).
  - `NameMap` maps Lucid signals to SV names.
- **`alchitry_build::prepare`** (`crates/alchitry_build/src/lib.rs`):
  - refuses to build when the workspace has errors
  - stages translated `.sv`, user and component `.v`/`.sv`, `lucid_globals.sv` and `name_map.json`
  - skips IP stubs and primitive stubs
  - `process.rs` already streams output from child processes and supports cancelling them
- **`alchitry_project::Workspace`** (`crates/alchitry_project/src/{lib,alp}.rs`):
  - `FileRole` has Source, Extern, Library, IpStub and Primitive.
  - `build_inputs()` provides board, top, files and `IpCoreInfo { sim_sources, .. }`.
  - `.alp` parsing lives in `alp.rs`.
- **`lucid_analysis::top_interface` / `module_interface`** give the Lucid port shapes (`Width::{Bits, Array, Struct}`, signedness, direction).
- **Primitive sim models:**
  - `alchitry_library/library/primitives/xilinx_7series/unisims/*.v` (full Unisim models, including `glbl.v`)
  - `ice40/cells_sim.v`
  - Only `stubs.v` is embedded today.
- **OSS CAD Suite `2026-12-08`** (inspected linux-x64: 672 MB compressed, 19,112 entries):
  - **Contents we need:**
    - Verilator: `libexec/verilator_bin`, 20 MB, plus `share/verilator` with `verilated.mk` and `include/`
    - Icarus: `libexec/ivl` + `ivlpp` + `vvp`, `lib/ivl/*.vpi`, `lib/libvvp.so`, about 70 MB
    - Python 3.11: `libexec/python3.11`, `lib/libpython3.11.so` and `lib/python3.11`
    - **cocotb `2.1.0.dev0`** (with `cocotb_tools/runner.py`) and pytest
    - **Cu build (`ice40` profile):**
      - `libexec/nextpnr-ice40`: 237 MB, a single binary with all iCE40 chip databases built in (no `share/nextpnr/ice40`); 33 MB with xz
      - `libexec/yosys` (33 MB), `libexec/yosys-abc` (35 MB), `share/yosys/ice40/*` and `share/yosys/plugins/slang.so` (12.5 MB, needed to read our SystemVerilog)
      - `libexec/icepack`, plus `libexec/icetime` with `share/icebox/chipdb-8k.txt` (38 MB) and `timings_hx8k.txt` for timing reports
  - **Largest parts we don't need:**
    - the other nextpnr architectures: `nextpnr-ecp5` (113 MB), `-nexus`, `-himbaechel`, `-generic`, all of `share/nextpnr` (himbaechel chip databases), and the other `share/icebox` chip databases
    - `lib/python3.11` site-packages for amaranth, migen and pip
    - `libLLVM` and GHDL
    - the formal solvers: z3, cvc4/5, pono, yices, avy
    - surfer, gtkwave, Qt and GTK
    - Icarus's unused code generators (`vhdl.tgt`, `pcb.tgt`, `vlog95.tgt`)
  - **What it lacks:**
    - a C++ compiler and `make`, needed only for Verilator (now opt-in, using the system's)
    - perl: `bin/verilator` is a perl wrapper, so we call `verilator_bin` directly with `VERILATOR_ROOT` set
  - **Checked against the bundled Icarus 14.0 (devel)** with a sample of translator output:
    - Compiles: packages with header `import`, packed structs and struct literals, packed multi-dimensional arrays, size casts, `generate for` instance arrays, `always_ff`/`always_comb`, `for (logic [31:0] ...)`.
    - Fails: the streaming operator `{<<8{x}}` (syntax error), which `translate.rs` emits for `$reverse`.
    - Warns only: "constant selects in always_* processes are not fully supported". This is harmless (the block becomes sensitive to the whole signal) and is filtered from output.
    - Commands can be read from stdin (`$fgets` on `32'h8000_0000`) and replies flushed with `$fflush`. A trivial counter harness ran 1M clock cycles in 0.28 s.
  - **Launchers:** `bin/*` are small shell launchers that set the library path and exec `libexec/*`.
- **The other platforms in the same `2026-12-08` release** (all `.tgz` with a GitHub `digest` sha256; listed but not extracted):

  | Platform | Archive | Layout | cocotb / pytest | Symlinks |
  |---|---|---|---|---|
  | linux-x64 | 705 MB | `bin/` shell launchers → `libexec/`, `lib/*.so` (ELF) | 2.1.0.dev0 egg, pytest | yes |
  | linux-arm64 | 647 MB | same as linux-x64 | 2.1.0.dev0 egg (aarch64), pytest | 90 |
  | darwin-arm64 | 532 MB | same launchers, `lib/*.dylib` (Mach-O, 81 dylibs) | 2.1.0.dev0 egg, pytest | 403 |
  | windows-x64 | 590 MB | MinGW: real `bin/*.exe` (`vvp.exe`, `iverilog.exe`, `verilator_bin.exe`, `yosys.exe`, `nextpnr-ice40.exe` 236 MB, `icepack.exe`, `icetime.exe`, `fst2vcd.exe`), `lib/ivl/ivl.exe`, 244 DLLs (274 MB) in `bin/` and `lib/`, Python as `lib/python3.11.exe` + `lib/libpython3.11.dll` | **none** | none |

  - No platform ships a C++ compiler or `make`.
  - Windows' Python is a MinGW build (platform tag `mingw_x86_64`), so pip can't install PyPI's `win_amd64` cocotb wheel into it, and building cocotb from source would need a compiler.
  - PyPI has `cocotb-2.1.0-cp311-cp311-win_amd64.whl` (659 KB), plus macOS and manylinux x86_64 wheels but **no linux-aarch64 wheel**.
  - [python-build-standalone](https://github.com/astral-sh/python-build-standalone) publishes `cpython-3.11.18+20261201-x86_64-pc-windows-msvc-install_only_stripped.tar.gz` (25.5 MB, with a sha256 digest).
- **`alchitry_build/src/process.rs` cancellation** puts children in a process group and kills the group on unix. On Windows it only calls `child.kill()`, so grandchildren (for example `vvp` started by Python, or Vivado's helpers) would survive a cancel.
- **cocotb runner:** `cocotb_tools.runner.get_runner("verilator"|"icarus")` with `.build(sources, hdl_toplevel, parameters, build_args, waves, build_dir)` and `.test(test_module, hdl_toplevel, testcase, results_xml, waves)`. Its Verilator flow adds `--vpi --public-flat-rw`.
- **Alchitry Labs reference:** `simulation/ProjectSimulator.kt` (rate-paced clock loop) and `AlchitrySimulator.kt` / `IoSimulator.kt` (board pin binding through ACF pin names, LED duty accumulation). Only the board-binding idea is reused.

### Key Decisions
- **Four platforms, one data-driven layout** (chosen by you, verified with a GitHub Actions matrix).
  - `Platform { WindowsX64, LinuxX64, LinuxArm64, MacArm64 }` is detected at runtime from `cfg!(target_os/arch)`. Every OS-specific fact lives in `toolchain.toml` `[platforms.<name>]` tables, not in `cfg` branches: archive URL and sha256, binary format (`pe`/`elf`/`macho`), executable suffix, where each tool lives, library dirs and extensions, and the Python source. The trim, locate and smoke code just reads those tables.
  - Tool paths: on unix the real binaries in `libexec/` are called directly with the library path set (`LD_LIBRARY_PATH` / `DYLD_FALLBACK_LIBRARY_PATH`), skipping the `bin/` shell launchers. On Windows `bin/*.exe` are called directly, with `bin` and `lib` prepended to `PATH` so the DLLs are found.
- **Python and cocotb per platform.**
  - linux-x64, linux-arm64, macOS: the OSS CAD Python 3.11 with its bundled cocotb `2.1.0.dev0` egg and pytest, pruned as before. A released wheel isn't an option everywhere (there is no linux-aarch64 wheel), so the bundled build stays the default on these three.
  - Windows: an **overlay**. The MinGW Python is dropped during trimming, and the install adds the pinned python-build-standalone CPython 3.11 (`install_only_stripped`) under `python/`. The pinned wheels are unpacked into its `Lib/site-packages`: cocotb 2.1.0 `cp311-win_amd64`, plus pure-Python pytest, pluggy, iniconfig, packaging, colorama and find_libpython. A wheel is a zip, so this needs no pip and no network beyond the pinned URLs, and everything is sha256-checked.
  - Windows and unix therefore differ slightly in cocotb version (2.1.0 vs 2.1.0.dev0). Our runner uses only the stable 2.x API, and `toolchain status` reports the cocotb version.
- **cocotb from OSS CAD Suite, with Icarus as the default everywhere** (chosen by you). marlin is dropped.
  - Verilator is opt-in: `--simulator verilator`, `@alchitry.target(..., simulator="verilator")`, or `SimOptions.default_simulator` (what the GUI toggle will set).
  - It needs a system C++20 compiler and `make`. `alchitry_toolchain::detect_cxx()` probes `ALCHITRY_CXX`, `CXX`, `c++`, `g++` and `clang++` by compiling a tiny C++20 coroutine file, and checks for `make` (`ALCHITRY_MAKE`, `make`, `gmake`). The result is cached per install and reported by `toolchain status`.
  - Without a compiler, Verilator requests fail with a clear reason, and Icarus keeps working.
- **A sim manifest JSON is the Rust ↔ Python boundary.** No PyO3 is needed in this step.
  - Rust stages the design and writes `sim_manifest.json`. It contains:
    - sources, include dirs, defines and the `lucid_globals` package
    - toolchain paths
    - the name map
    - each target's Lucid port shapes
  - The pure-Python runner reads only this file.
  - A future wheel adds a PyO3 `alchitry.project` module that produces the same manifest in-process. The runner and the user API stay unchanged, and `alchitry.build` follows the same pattern.
- **Two-phase run.** `python -m alchitry.runner collect <files>` imports the test files and prints each test's target, params and simulator as JSON. Rust then:
  1. validates the params with `lucid_analysis` (constraints, required params, port shapes via `module_interface` under that env)
  2. writes the manifest
  3. calls `python -m alchitry.runner run --manifest ...`, which builds each group once through `cocotb_tools.runner` and runs its tests, filtered by `testcase`

  This keeps Lucid semantics in Rust.
- **Parameters are passed with `-G`/`parameters=`,** with no generated wrapper top. The `dut` is the real module, so its hierarchy matches the translated SV and the waveform.
- **A dedicated tool-manager crate, `alchitry_toolchain`, owns everything about OSS tools**, so Labs can update them at runtime and `xtask` is only a thin dev and dist wrapper. Its modules:
  - `catalog`: releases.
  - `store`: installs and the active selection.
  - `install`: fetch, verify, extract, trim, shims, smoke test, activate.
  - `update`: checks for newer releases.
  - `cxx`: compiler detection.
  - `locate`: finding the active toolchain.

  Trimming lives in the crate (not in `xtask`) because runtime updates must be trimmed exactly like dev installs.
- **Versioned side-by-side installs with an atomic active pointer.**
  - Each install is `<store>/<id>/` (id = `oss-cad-<date>-<profiles-hash>`) containing the trimmed tree plus `toolchain.json` (versions, profiles, size report, smoke result, compiler probe).
  - The user store lives in the user data dir, via `dirs::data_local_dir()`: Linux `~/.local/share/alchitry/toolchains`, macOS `~/Library/Application Support/alchitry/toolchains`, Windows `%LOCALAPPDATA%\alchitry\toolchains`. `state.json` records `active`, and is replaced atomically by writing a temp file and renaming it (`std::fs::rename` replaces an existing file on Windows too).
  - Install ids are kept short (`oss-<yyyymmdd>-<8-hex profiles hash>`, used instead of the longer `oss-cad-` form) so Windows paths stay under `MAX_PATH`. On Windows `remove` reports "in use" if a running simulator still has files open, instead of deleting part of the tree.
  - An install goes into `<store>/.staging/<id>` and is renamed into place only after the smoke test passes. A failed or cancelled install never touches the active one, and keeping the previous install makes rollback a single `use`.
  - Locating order: `ALCHITRY_TOOLCHAIN` → the user store's active install → the bundled install at `<exe_dir>/toolchain` (read-only) → `target/toolchain` (dev). If nothing is found, `locate()` returns `Missing { suggested: Release }`, so the GUI can offer a first-use download and the CLI can print the install command.
  - This supports both distribution choices without code changes: ship with a bundled default that can be overridden by user updates, or ship without one and install on first use.
- **Release sources behind a trait.**
  - `Pinned`: the release embedded in this binary's `toolchain.toml` (date, per-platform URL, sha256). This is the vetted default.
  - `OssCadLatest`: the GitHub releases API for `YosysHQ/oss-cad-suite-build`, verified with the asset `digest` sha256 that the API provides.
  - Later, an Alchitry-hosted channel JSON of vetted releases can be added as another implementation without changing callers.
  - Updates are never trusted blindly. Every install, from any source, must pass the same smoke test before it can become active.
- **Profiles** (keep-lists in `toolchain.toml`), selected per install:
  - `sim`: Icarus (`ivl`, `ivlpp`, `iverilog`, `vvp`, `lib/ivl` minus the unused `.tgt` files), Verilator (`verilator_bin`, `share/verilator`), Python 3.11 with cocotb, cocotb_tools, find_libpython and pytest, and `fst2vcd`.
  - `ice40`: `yosys`, `yosys-abc`, `share/yosys/{ice40,include,*.v}`, `plugins/slang.so`, `nextpnr-ice40`, `icepack`, `icetime`, `share/icebox/{chipdb-8k.txt,timings_hx8k.txt}`. The 237 MB `nextpnr-ice40` binary can't be reduced without a custom build; it's 33 MB compressed.
  - The default install is `sim` plus `ice40`.
- **Automatic trimming** (`alchitry_toolchain/src/trim.rs`) keeps the official binaries untouched and just deletes what isn't needed.
  1. The profile keep-lists select `bin`/`libexec` names and data globs.
  2. The kept ELF, Mach-O and PE files, plus `lib/ivl/*` (`.vpi`, `ivl(.exe)`), Python extension modules, cocotb's `libcocotbvpi_*` and yosys plugins, are scanned with the `goblin` crate: `DT_NEEDED` (ELF), `LC_LOAD_DYLIB` with `@rpath`/`@loader_path`/`@executable_path` resolution (Mach-O), and the PE import table (Windows). Only the library files reached that way are kept, from `lib/*.so*`, `lib/*.dylib`, or `bin/*.dll` and `lib/*.dll`. On Windows, imports of system DLLs (`KERNEL32`, `api-ms-win-*`, `ucrtbase`, `msvcrt`, …) that aren't in the tree are ignored, not treated as missing.
     On Windows the MinGW Python files are removed (`lib/python3*`, `lib/python3*.exe`, `lib/libpython3*.dll`), unless the closure shows a kept binary imports `libpython3.11.dll`, in which case the DLL alone stays. The Python overlay is added after trimming.
  3. Python is pruned:
     - from the stdlib: `test`, `idlelib`, `tkinter`, `ensurepip`, `lib2to3`
     - from site-packages, everything except cocotb, cocotb_tools, find_libpython and pytest with its dependencies
  4. Debug binaries (`*_dbg`) are dropped.
  5. A smoke test and a size report against the profile budgets run before the tree is accepted.
- **No compiler or make is shipped.** `zig` and the GNU make build from the previous plan are dropped.
  - A tiny `verilator` shim script sets `VERILATOR_ROOT` and runs `verilator_bin`, replacing the perl wrapper: `bin/verilator` (sh) on unix and `bin/verilator.cmd` on Windows. cocotb finds it through `PATH`/`PATHEXT`; Rust calls `verilator_bin` directly.
  - `verilated.mk`'s `PYTHON3` is pointed at the bundled Python.
  - Verilator uses the detected system `CXX` and `MAKE`.
- **Waveforms for everything** (as you asked): every build writes FST (`vvp -fst` on Icarus, `--trace-fst` on Verilator).
- **`$is_sim()` is 1 in simulation:** `lucid_sv::translate_with(db, project, &TranslateOptions { simulation: true })`. The build keeps 0.
- **SV testbenches don't go through cocotb.** Rust runs them directly: by default `iverilog -g2012` and then `vvp -fst`, or, when Verilator is selected, `verilator --binary --timing --assert --trace-fst` and then the executable. They share staging, the toolchain and the report types.
- **The interactive engine is an internal Rust API** (chosen by you), not exposed through the CLI or the LSP.
  - **One generated SV harness runs on both simulators.** `alchitry_interactive_tb.sv` instantiates the top module, reads line-based commands from stdin (`$fgets` on `32'h8000_0000`) and writes snapshot lines with `$fflush`.
  - The harness toggles the clock with `#` delays and accumulates per-bit high counts for bound outputs inside the simulation.
  - It runs on Icarus by default (`vvp -n`). On Verilator it is built with `--binary` (which implies `--timing`) using the system compiler.
  - This replaces the planned C++ harness, so no compiler is needed for the default path.
  - Running it as a child process keeps crashes isolated from GPUI.
- **Test files are listed in `.alp`** with a new optional `"testFiles": [{"file": {...}}]` key. The CLI also accepts paths. `.py` files are Python tests; `.sv`/`.v` files are SV testbenches with `FileRole::Test`, which are analyzed for diagnostics and excluded from builds.

### Proposed Changes
**Tool manager (`crates/alchitry_toolchain`, embedded `toolchain.toml`)**
- `toolchain.toml` (embedded with `include_str!`, parsed with `toml`) contains:
  - `[oss_cad] date`, plus `[platforms.<windows-x64|linux-x64|linux-arm64|darwin-arm64>]` with `url`, `sha256`, `size`, `binary_format`, `exe_suffix`, `tool_dirs` (for example `iverilog = "libexec"` on unix and `"bin"` on Windows), `lib_dirs`, `lib_exts`, `lib_env` (`LD_LIBRARY_PATH`, `DYLD_FALLBACK_LIBRARY_PATH` or `PATH`) and `python = "oss-cad" | "standalone"`
  - `[python.standalone.windows-x64]` with the python-build-standalone `url` and `sha256`, plus `wheels = [{ name, url, sha256 }]` (cocotb 2.1.0 `win_amd64` and the pure-Python pytest set)
  - `[cocotb] wheel = "bundled" | "<version>"` with a sha256 per platform, optionally replacing the bundled dev snapshot on the oss-cad-Python platforms where a wheel exists
  - `[profiles.sim]` and `[profiles.ice40]`: `keep_bin`, `keep_globs`, `python_keep` (sim only) and `budget_mb`
  - `default_profiles = ["sim", "ice40"]`
- `catalog.rs`: `Release { id, date, platform, url, sha256, size }`, the `ReleaseSource` trait, `Pinned` and `OssCadLatest`. The latter uses `ureq` against `api.github.com/repos/YosysHQ/oss-cad-suite-build/releases`, picks the asset for the host triple and uses its `digest` field. A release without a digest is refused.
- `store.rs`: `Store::user()` (the data dir), `Store::bundled()` (`<exe_dir>/toolchain`, read-only) and `Store::dev()` (`target/toolchain`). It provides `list() -> Vec<Installed>`, `active()`, `set_active(id)` (atomic `state.json`), `remove(id)` (refused for the active or a bundled install), and a lock file so two processes never install at once.
- `install.rs`: `Installer::install(&Release, &[Profile], &Progress, &CancelToken) -> Result<Installed>`. In order:
  1. a streamed download to `<store>/cache/` with resume and a sha256 check; a mismatch deletes the file
  2. extract (`flate2` + `tar`) into `.staging/<id>`. Unix keeps symlinks (macOS has 403). On Windows any symlink entry is materialised as a copy of its target (the current archive has none), so no Developer Mode or admin rights are needed.
  3. `trim.rs`
  4. `overlay.rs` (Windows only): download and verify the standalone CPython and the pinned wheels into the cache, extract the CPython into `python/` and unpack the wheels into `python/Lib/site-packages`
  5. `shims.rs`: the `verilator` shim (sh or `.cmd`), plus the `verilated.mk` `PYTHON3` patch
  6. `smoke.rs` (below)
  7. write `toolchain.json` and rename into place
  8. activate, unless the caller asks it not to

  The cache archive is kept until the next successful install, so a re-trim (`--force`) doesn't download again.
- `smoke.rs`, which runs only the checks for the installed profiles:
  - `iverilog -V`, then an Icarus run of a counter plus a stdin-driven harness
  - `python3 -c 'import cocotb, cocotb_tools.runner'`, then a cocotb counter test on Icarus
  - `verilator --version` and `--lint-only`. If a compiler is detected, also a cocotb Verilator test and a `--binary --timing` hello-world (otherwise these are recorded as skipped).
  - `ice40`: yosys `read_slang` + `synth_ice40` of a blinky, `nextpnr-ice40 --hx8k --package cb132` with a small PCF, `icepack` and `icetime -d hx8k`
- `update.rs`: `check_updates(&dyn ReleaseSource, &Store) -> Option<Release>`, which compares release dates with the active install.
- `cxx.rs`: `detect_cxx() -> CxxStatus`. On Windows it probes `ALCHITRY_CXX`, `g++` and `clang++` (MinGW-w64 targets only; `cl.exe` is rejected with a hint) and `ALCHITRY_MAKE`, `make` and `mingw32-make`. On macOS it uses the Xcode Command Line Tools `clang++` and `make`, and if they are missing it suggests `xcode-select --install`.
- `platform.rs`: `Platform::host()` and the parsed `[platforms.*]` table (`PlatformSpec`). Running on an unsupported host returns a clear `Unsupported` error.
- `locate.rs`: `Toolchain::locate() -> Result<Toolchain, Missing>`, with `path(tool)` (applying `tool_dirs` and `exe_suffix`), `command(tool)` and `env()`. The environment it sets:
  - `PATH` (toolchain `bin` first; on Windows also `lib` and `python`)
  - the platform's library path variable (`LD_LIBRARY_PATH` or `DYLD_FALLBACK_LIBRARY_PATH` pointing at `lib`)
  - `VERILATOR_ROOT`
  - `PYTHONHOME` (`<root>` or `<root>/python`), plus `PYTHONPATH` including the `alchitry` package
  - cocotb's `LIBPYTHON_LOC` (`libpython3.11.so`, `libpython3.11.dylib` or `python/python311.dll`)
  - `CXX`/`MAKE` from `CxxStatus` when they are available
- Progress and cancellation are plain callback and token types, with no async. The CLI renders them as a progress line; GPUI and the future wheel bind them to their own UI.

**Dev and distribution (`xtask/`, `.cargo/config.toml`)**
- `cargo xtask toolchain [--release <date>|latest] [--profile sim,ice40] [--force]` calls `Installer` with `Store::dev()`.
- `cargo xtask dist --toolchain bundled|none` builds `alchitry` in release mode into `dist/alchitry-<ver>-<triple>/`, together with `python/alchitry/`. With `bundled`, it also copies the dev install as `toolchain/`. The output is a `.tar.gz` on unix and a `.zip` on Windows. `dist` builds for the host only; each CI runner produces its own platform's archive.
- `.cargo/config.toml` adds the alias `xtask = "run -p xtask --"`.

**Process trees on Windows (`crates/alchitry_build/src/process.rs`)**
- On Windows each spawned child is assigned to a Job Object created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (`windows-sys`). `terminate` calls `TerminateJobObject`, so grandchildren die too, and closing the handle also cleans up if the host exits. The unix process-group path is unchanged.
- `alchitry_sim` (Python driver, SV benches, interactive harness) reuses this module, so cancel and crash isolation behave the same on every platform.
- Child stdout/stderr are decoded lossily and `\r\n` is normalised, so Windows output parses the same way.

**Cross-platform CI (`.github/workflows/ci.yml`)**
- `check` job on `ubuntu-latest`: `cargo fmt --check` and `cargo clippy --workspace --all-targets`.
- `test` matrix on `windows-latest`, `ubuntu-latest`, `ubuntu-24.04-arm` and `macos-14`:
  - `cargo test --workspace`
  - `cargo xtask toolchain` (the real pinned install, with the download cache kept by `actions/cache` keyed on the `toolchain.toml` hash)
  - the `alchitry_toolchain` smoke tests, the `alchitry_sim` integration tests and `python/tests`
  - Verilator paths with the runner's compiler: Ubuntu g++, macOS clang++, and on Windows MinGW g++ and make from the preinstalled MSYS2 (`C:\msys64\ucrt64`)
  - uploads the size report and failing test reports as artifacts
- A test that needs the toolchain fails, rather than skipping, when `ALCHITRY_REQUIRE_TOOLCHAIN=1` (set in CI), so a broken platform can't pass silently.

**CLI (`alchitry toolchain`)**
- `status [--json]`: installs, active install, profiles, sizes, compiler status, available update.
- `install [--release <date>|latest] [--profile ...]`, `update [--check]`, `use <id>`, `remove <id>`.
- All of these are thin calls into `alchitry_toolchain`, which is the same API GPUI will call.

**Simulation core (`crates/alchitry_sim`)**
- `stage.rs` splits `alchitry_build`'s staging into a public `alchitry_build::stage_sources(&Workspace, &Path, StageTarget::{Build, Simulation})`. For Simulation it:
  - translates with `simulation: true`
  - adds the full primitive models for the board family, staging only the modules that are instantiated, plus `glbl.v` for Xilinx
  - adds IP `sim_sources` in place of stubs
  - reports clear errors that name the instance for clock-generation primitives and IP, and for top-level inouts
  - lists SV test files separately
- `manifest.rs` builds a `SimManifest` for each run: the staged sources and the toolchain paths, plus one `SimTarget` for each requested `(module, params, simulator)`. Each target holds:
  - `-G` values, rendered as SV literals
  - port shapes from `lucid_analysis::module_interface` under the target's env, flattened to bit offsets in the translator's packing order (the last array element is index 0, and struct members follow the typedef order)
  - the build hash
- `py_driver.rs` runs Python tests:
  1. spawn `python3 -m alchitry.runner collect`
  2. validate the targets and params, then write the manifest
  3. spawn `python3 -m alchitry.runner run`, passing `--jobs` so build groups run in parallel
  4. stream the output through `alchitry_build::process` and read JSON-lines results into `TestReport`s

  If the child process crashes, its tests are reported as `Errored`.
- `simulator.rs`: `resolve_simulator(cli, per_test, default) -> Simulator` (Icarus when nothing is set), plus `require(Simulator, &Toolchain)`. For Verilator without a usable compiler, `require` returns an `Unavailable` reason.
- `sv_bench.rs` builds and runs SV testbenches on Icarus by default (`iverilog -g2012 -s <top> -o`, then `vvp -n ... -fst`) or on Verilator (`--binary --timing --assert --trace-fst -j N`).
  - It turns the output (`%Error`, `$error`, `$fatal`, assertion failures, missing `$finish`) and the exit status into a `TestReport`.
  - Icarus's known harmless "sorry: constant selects in always_*" lines are filtered out.
- `interactive.rs` provides `InteractiveSim`:
  - **Harness.** `harness.rs` generates `alchitry_interactive_tb.sv` from the top ports and the `BoardBinding`. It's built with `iverilog -g2012` (default) or `verilator --binary -O2`, cached by a content hash. The harness:
    - reads one text command per line on stdin: `I <port> <hex>` (set input), `R <cycles>` (run), `S` (snapshot), `X` (exit)
    - toggles the clock with `#` delays and accumulates per-bit high counts for bound outputs
    - prints `S <cycle> <hex counts...> <7seg state>` and calls `$fflush`
  - **Worker thread.** It paces `Run` batches to the target rate, as Labs' `ProjectSimulator.kt` does, and handles pause, resume, restart and `SetRate`.
  - **Board binding** (`BoardBinding::from_project`) maps ACF pin names to ports, using `alchitry_boards` pin tables and the project's `ConstraintSet`. It covers the clock, reset, LEDs, and the Io V1/V2 buttons, DIP switches, LEDs and 7-segment display.
- `report.rs`: serde types `TestReport`, `TestStatus` and `RunSummary`.

**Python package (`python/alchitry/`, pure Python; built later as a wheel)**
- `__init__.py`: `target`, `lucid`, `clock`, `reset` and `manifest()`.
- `lucid.py`: `LucidView` and `LucidHandle`, which handle array, struct and keyword-alias indexing, signedness and read-modify-write on top of cocotb handles, using the shapes in the manifest.
- `runner.py` has two commands:
  - `collect`: imports each test file with cocotb's decorator registry, reads the `alchitry.target` metadata and prints JSON
  - `run`: for each group, calls `get_runner(sim).build(sources=..., hdl_toplevel=..., parameters=..., includes=..., build_args=[...], waves=True, build_dir=<out>/build/<hash>)` and then `.test(test_module=..., testcase=[...], results_xml=..., waves=True)`. It converts the JUnit results (failure messages and tracebacks) into JSON lines.
- `py.typed` and type hints.
- `pyproject.toml` (setuptools now, switchable to maturin later) and `README.md`. A future PyO3 `alchitry._native` (`project`, `build`, `stage_sim() -> manifest`) can be added without changing these modules.

**CLI and project (`alchitry_cli`, `alchitry_project`, `lucid_sv`)**
- `alchitry sim` (in `main.rs`):
  - loads the `.alp` or paths
  - checks the workspace and refuses to run if there are errors
  - stages the design, then runs the Python driver and the SV benches
  - prints a pytest-style summary, writes `--report`, and exits with 1 if any test fails
- `alp.rs`: `testFiles` parsing, plus a new `FileRole::Test`. SV test files are analyzed for diagnostics; Python test files are only tracked. Test files are excluded from `build_inputs()`.
- `lucid_sv`: `TranslateOptions { simulation }` and `translate_with`. `$is_sim()` translates to `1'b1` when `simulation` is set.
- `lucid_sv` Icarus compatibility (applies to all output, since Vivado and Verilator accept the replacement too): `$reverse` no longer uses the streaming operator `{<<W{x}}`.
  - When the element count is known in the generic `module_types`, it becomes an explicit reversed concatenation (`{x[0], x[1], ..., x[N-1]}`).
  - When the count depends on a parameter, it becomes a temp net `R_reverse_<n>` filled by a `generate for` assign.
  - The existing `expr_parity`/`module_parity`/slang checks guard the change.

### Data Models / Contracts
```rust
// alchitry_toolchain
pub enum Tool { Iverilog, Vvp, Verilator, Python, Yosys, NextpnrIce40, Icepack, Icetime }
pub enum Profile { Sim, Ice40 }
pub enum Platform { WindowsX64, LinuxX64, LinuxArm64, MacArm64 }
impl Platform { pub fn host() -> Result<Self, ToolchainError /* Unsupported */>; pub fn key(self) -> &'static str /* "windows-x64" ... */; }
pub enum BinaryFormat { Pe, Elf, MachO }
pub struct PlatformSpec { pub archive: Artifact, pub binary_format: BinaryFormat, pub exe_suffix: String, pub tool_dirs: BTreeMap<Tool, String>,
                         pub lib_dirs: Vec<String>, pub lib_exts: Vec<String>, pub lib_env: String, pub python: PythonSource }
pub enum PythonSource { OssCad, Standalone { runtime: Artifact, wheels: Vec<Artifact> } }
pub struct Artifact { pub name: String, pub url: String, pub sha256: String, pub size: Option<u64> }
pub struct Release { pub id: String, pub date: String, pub platform: String, pub url: String, pub sha256: String, pub size: u64 }
pub trait ReleaseSource { fn latest(&self) -> Result<Release, ToolchainError>; fn get(&self, date: &str) -> Result<Release, ToolchainError>; }
pub struct Pinned; pub struct OssCadLatest;            // impl ReleaseSource
pub enum InstallKind { User, Bundled, Dev, Override }
pub struct Installed { pub id: String, pub root: PathBuf, pub kind: InstallKind, pub release: Release, pub profiles: Vec<Profile>,
                       pub size_bytes: u64, pub smoke: SmokeReport, pub installed_at: String }
pub struct Store { /* root, read_only */ }
impl Store { pub fn user() -> Self; pub fn bundled() -> Option<Self>; pub fn dev() -> Self; pub fn list(&self) -> Vec<Installed>;
             pub fn active(&self) -> Option<Installed>; pub fn set_active(&self, id: &str) -> Result<(), ToolchainError>;
             pub fn remove(&self, id: &str) -> Result<(), ToolchainError>; }
pub trait Progress: Sync { fn stage(&self, s: InstallStage); fn bytes(&self, done: u64, total: Option<u64>); fn log(&self, line: &str); }
pub enum InstallStage { Download, Verify, Extract, Trim, Smoke, Activate }
pub struct CancelToken(Arc<AtomicBool>);
pub struct Installer<'a> { pub store: &'a Store, pub activate: bool }
impl Installer<'_> { pub fn install(&self, r: &Release, p: &[Profile], pr: &dyn Progress, c: &CancelToken) -> Result<Installed, ToolchainError>; }
pub fn check_updates(src: &dyn ReleaseSource, store: &Store) -> Result<Option<Release>, ToolchainError>;
pub enum CxxStatus { Available { cxx: PathBuf, make: PathBuf, version: String }, Missing { reason: String } }
pub fn detect_cxx() -> CxxStatus;
pub struct Toolchain { pub installed: Installed, pub cxx: CxxStatus }
pub struct Missing { pub suggested: Release, pub hint: String }
impl Toolchain { pub fn locate() -> Result<Self, Missing>; pub fn has(&self, p: Profile) -> bool; pub fn path(&self, t: Tool) -> PathBuf;
                 pub fn command(&self, t: Tool) -> Command; pub fn env(&self) -> Vec<(OsString, OsString)>; }

// alchitry_sim
#[derive(Default)] pub enum Simulator { #[default] Icarus, Verilator }
pub enum Trace { Fst, Vcd, None }
pub struct SimOptions { pub out_dir: PathBuf, pub simulator: Option<Simulator> /* CLI override */, pub default_simulator: Simulator /* GUI toggle */,
                        pub trace: Trace, pub jobs: usize, pub filter: Option<String> }
pub fn stage(ws: &Workspace, out: &Path) -> Result<StagedDesign, SimError>;   // via alchitry_build::stage_sources(.., Simulation)
pub fn run_python_tests(d: &StagedDesign, files: &[PathBuf], tc: &Toolchain, o: &SimOptions, ws: &Workspace) -> Vec<TestReport>;
pub fn run_sv_bench(d: &StagedDesign, bench: &Path, tc: &Toolchain, o: &SimOptions) -> TestReport;

// sim_manifest.json (serde; the only contract the Python runner reads)
pub struct SimManifest { pub version: u32, pub sources: Vec<PathBuf>, pub includes: Vec<PathBuf>, pub defines: BTreeMap<String, String>,
                         pub toolchain: ToolchainPaths, pub name_map: PathBuf, pub out_dir: PathBuf, pub targets: Vec<SimTarget> }
pub struct SimTarget { pub id: String /* build hash */, pub module: String, pub sv_module: String, pub simulator: Simulator,
                       pub parameters: BTreeMap<String, String /* SV literal */>, pub ports: Vec<PortShape>, pub tests: Vec<TestRef> }
pub struct PortShape { pub lucid_name: String, pub sv_name: String, pub direction: Direction, pub signed: bool,
                       pub bits: u32, pub layout: Layout }
pub enum Layout { Bits, Array { len: u32, stride: u32, elem: Box<Layout> }, Struct { members: Vec<(String, u32 /* lsb */, u32 /* width */, bool, Layout)> } }
pub struct TestRef { pub file: PathBuf, pub module: String /* python module */, pub name: String }
pub struct TestReport { pub file: PathBuf, pub name: String, pub status: TestStatus, pub message: Option<String>,
                        pub traceback: Option<String>, pub location: Option<(PathBuf, u32)>, pub sim_time_ps: u64,
                        pub wall_ms: u64, pub waveform: Option<PathBuf>, pub output: String }
pub enum TestStatus { Passed, Failed, Errored, Skipped, ExpectedFailure }

// interactive (GPUI only)
pub struct BoardBinding { pub clock: String, pub reset: Option<(String, bool /* active low */)>, pub leds: Vec<BitRef>, pub io: Option<IoBinding> }
impl BoardBinding { pub fn from_project(ws: &Workspace) -> Result<Self, SimError>; }
pub struct InteractiveSim { /* worker thread + harness child process + channels */ }
impl InteractiveSim { pub fn start(d: &StagedDesign, b: BoardBinding, tc: &Toolchain, sim: Simulator /* Icarus default */, rate_hz: u64) -> Result<Self, SimError>;
    pub fn send(&self, c: SimCommand); pub fn snapshot(&self) -> BoardSnapshot; }
pub enum SimCommand { Pause, Resume, Restart, SetRate(u64), Reset(bool), Button(usize, bool), Dip(usize, usize, bool) }
pub struct BoardSnapshot { pub running: bool, pub rate_hz: f64, pub leds: [f32; 8], pub io: Option<IoSnapshot> }
```

### File Structure
```
.cargo/config.toml                  # NEW: xtask alias
Cargo.toml                          # MODIFIED: members xtask, alchitry_toolchain, alchitry_sim; deps ureq, sha2, flate2, tar, zip, goblin, globset, toml, dirs, fs4 (lock), windows-sys (Windows only)
.github/workflows/ci.yml            # NEW: fmt/clippy + 4-platform test matrix with real toolchain install
crates/alchitry_toolchain/          # NEW: the tool manager (used by CLI now, GPUI and the wheel later)
  toolchain.toml                    # pinned OSS CAD release for 4 platforms (url + sha256 + layout), Windows CPython + wheel pins, cocotb pin, profiles sim/ice40 + per-platform budgets
  src/{lib,platform,catalog,store,install,trim,overlay,shims,smoke,update,cxx,locate}.rs
  smoke/{counter.sv,harness_tb.sv,test_counter.py,blinky.sv,blinky.pcf}
  tests/{platform,catalog,store,trim,overlay,install,smoke}.rs, tests/fixtures/{elf,macho,pe}/*
crates/alchitry_build/src/process.rs  # MODIFIED: Windows Job Object tree-kill, CRLF-tolerant line reading
xtask/src/{main,dist}.rs            # NEW: thin wrappers (toolchain -> Installer on Store::dev, dist bundled|none)
crates/alchitry_sim/                # NEW
  src/{lib,stage,manifest,simulator,py_driver,sv_bench,harness,interactive,report}.rs
  tests/{manifest,python_tests,sv_bench,interactive}.rs, test_data/projects/*
python/alchitry/{__init__,lucid,runner}.py, py.typed   # NEW: pure-Python package (future wheel)
python/pyproject.toml, python/tests/test_lucid_view.py # NEW: pure unit tests for Layout slicing
crates/lucid_sv/src/{lib,translate}.rs        # MODIFIED: TranslateOptions { simulation }, $reverse without streaming operator
crates/alchitry_build/src/lib.rs              # MODIFIED: public stage_sources(StageTarget)
crates/alchitry_project/src/{lib,alp}.rs      # MODIFIED: FileRole::Test, testFiles
crates/alchitry_cli/src/main.rs               # MODIFIED: `sim` and `toolchain` subcommands
crates/alchitry_library/library/projects/Lucid/<template>/tests/  # NEW: example Python + SV testbenches
```

### Architecture Diagram
```mermaid
graph LR
  XT[xtask toolchain] --> Mgr[alchitry_toolchain]
  TCLI[alchitry toolchain] --> Mgr
  GPUI --> Mgr
  Mgr --> Src[release sources]
  Mgr --> Store[versioned store]
  Store --> TC[active trimmed OSS CAD]
  CLI[alchitry sim] --> WS[Workspace check]
  WS --> Stage[stage_sources sim]
  Stage --> Man[sim_manifest json]
  CLI --> PyD[py_driver]
  PyD --> Run[alchitry runner python]
  Man --> Run
  Run --> Cocotb[cocotb runner]
  Cocotb --> Ica[Icarus default]
  Cocotb --> Ver[Verilator opt-in]
  Cxx[system C++ compiler] --> Ver
  CLI --> SVB[sv_bench]
  Stage --> SVB
  SVB --> Ver
  SVB --> Ica
  TC --> Ver
  TC --> Ica
  GPUI[future GPUI] --> Inter[InteractiveSim]
  Inter --> Harness[SV harness child]
  Harness --> Ica
  Harness --> Ver
  Ica --> FST[waveforms]
  Ver --> FST
  Run --> Report[TestReport json]
  SVB --> Report
```

### Risks
- **Icarus is now the default, so its SV coverage matters most.**
  - The sample check found only the streaming operator failing. That is fixed in the translator, and a corpus test compiles every translated example project with Icarus.
  - Anything else it finds is fixed in the translator when a universal SV form exists. Otherwise it is documented, with Verilator as the workaround.
- **Icarus speed for the interactive board.** A trivial design ran at about 3.5 M cycles/s, but real designs will be much slower. The engine reports the achieved rate, and Verilator is the opt-in fast path. If that isn't enough, a C++ Verilator harness can be added later behind the same `InteractiveSim` API.
- **System compilers vary for Verilator.** `detect_cxx` requires C++20 coroutine support for `--timing`. Verilator's generated code and cocotb's `libcocotbvpi_verilator.so` are compiled or linked with the system g++/clang against OSS CAD's `libpython`. The smoke test exercises this when a compiler is present, and a failure marks Verilator unavailable instead of breaking installs.
- **Runtime updates from nightly OSS CAD releases can regress.** Every install must pass the smoke test before it can become active, the previous install is kept for `use <id>` rollback, and `Pinned` stays the default source. A release whose layout changes so much that the keep-lists no longer match fails the smoke test and is never activated.
- **Trimming removes something needed.** The keep-lists, plus the dependency closure, are checked by the smoke test, and the install fails before the tree is accepted. The downloaded archive stays in the cache, so a re-trim doesn't download again.
- **`nextpnr-ice40` size** (237 MB installed) can't be reduced by trimming alone. It's 33 MB compressed, so this mainly affects disk use. A slimmer HX8K-only build would need a custom build, which you wanted to avoid.
- **cocotb snapshot.** OSS CAD bundles a `2.1.0.dev` build. The `[cocotb]` pin can install a released wheel instead. The API we use (`cocotb_tools.runner`, triggers, `parametrize`) is the same in 2.0 and 2.1.
- **Unisim models under Verilator.** `-Wno-*` is used for delay warnings, and only the primitives that are instantiated are staged. Clock-generating primitives and IP are refused, with a message naming the instance.
- **Port packing order** for structs and arrays must match the translator. A loopback test round-trips every bit position through `alchitry.lucid`.
- **cocotb on Windows mixes toolchains.** The MSVC-built cocotb VPI module (`cocotb/libs/libcocotbvpi_icarus.vpl`) is loaded by the MinGW-built `vvp.exe` and then loads the standalone `python311.dll`. VPI is a plain C interface, so this should work, and cocotb supports Icarus on Windows. The Windows smoke test (a cocotb counter on Icarus) settles it in the first step. Fallback: pin Icarus from cocotb's documented Windows source (the bleyer.org installer or an MSYS2 package) for the overlay instead of OSS CAD's.
- **Windows interactive harness.** `$fgets` on `32'h8000_0000` reads stdin through the C runtime; on Windows, pipes need a `\n` terminator and explicit flushing, and the harness writes LF only. Covered by an Icarus stdin smoke test on the Windows runner.
- **macOS quarantine and signatures.** Files downloaded by our own HTTP client get no `com.apple.quarantine` attribute, and trimming only deletes files, so the upstream ad-hoc signatures stay valid. A `dist` archive downloaded through a browser would be quarantined; signing and notarisation are out of scope and noted in the README.
- **Windows file locking and antivirus.** Deleting or renaming an install that a running simulator holds open fails. `remove` reports "in use", and staging uses a fresh directory, so it never renames over open files. Defender scanning slows extraction of ~17k files; progress is reported per stage and CI timings are recorded.
- **CI cost and flakiness.** Each runner downloads 0.5–0.7 GB, cached via `actions/cache`. GitHub release downloads can fail transiently, so the installer resumes partial downloads and CI retries once.
- **Compile time.** Builds are cached by content hash, and `--jobs` runs build groups in parallel. Icarus compiles quickly; Verilator builds are the slow path.
- **Labs and the `testFiles` key:** if Labs rejects unknown `.alp` keys, test files can still be passed as CLI paths. Saving `.alp` files is a GPUI-step concern.

# Testing

### Validation Approach
- Install the real toolchain with `cargo xtask toolchain` before running the simulation tests. Tests that need it find it through `alchitry_toolchain`; if it is missing, they fail with an instruction instead of passing silently.
- Verilator tests run when `detect_cxx()` finds a compiler on this machine (g++ is available here). They are reported as skipped, not passed, otherwise.
- **Platforms:** locally only linux-x64 can run. The GitHub Actions matrix (`windows-latest`, `ubuntu-latest`, `ubuntu-24.04-arm`, `macos-14`) runs the same toolchain, smoke, simulation and Python tests on all four platforms with `ALCHITRY_REQUIRE_TOOLCHAIN=1`. A step counts as done only when the workflow is green on every platform. Platform-table logic (layout resolution, PE/ELF/Mach-O closure, env construction, symlink handling) is also unit-tested on every host using small synthetic binaries/fixtures, so it doesn't depend on the matching OS.
- The tool-manager logic is tested offline against a local fixture `ReleaseSource`: small synthetic tarballs served from a temp dir, so no network is needed.
- Run `cargo test --workspace`, `cargo clippy --workspace --all-targets` and `cargo fmt --all -- --check` at each stage.
- Run the Python layer end to end through `alchitry sim` on fixture projects. Run `python/tests` with the bundled Python.

### Key Scenarios
- **Toolchain manager:**
  - sha256 verification, including a corrupted download that is rejected and deleted
  - installing the same release twice is idempotent
  - the real trimmed tree passes the smoke test for `sim` and `ice40` (Cu blinky through yosys/slang, nextpnr-ice40 hx8k/cb132, icepack, icetime) and stays within the budgets; sizes are recorded
  - `toolchain.json` records versions, profiles and the compiler probe
  - side-by-side: installing a second (fixture) release, `use` switches back (rollback), and `remove` refuses the active and bundled installs
  - a cancelled install, or one whose smoke test fails, leaves the active install and `state.json` unchanged
  - locate order: `ALCHITRY_TOOLCHAIN` → user active → bundled → dev, and `Missing` with a suggested release when nothing is installed
  - `check_updates` reports a newer fixture release and nothing when up to date; a source asset without a digest is refused
  - `detect_cxx` reports Missing when `ALCHITRY_CXX` points at a nonexistent compiler; on Windows it rejects `cl.exe` and accepts MSYS2 `g++`/`mingw32-make`
- **Platforms (CI matrix):**
  - the pinned archive for each platform verifies and installs, and its size report fits the per-platform budget
  - Windows: the MinGW Python is removed, the standalone CPython and cocotb 2.1.0 overlay import cleanly, and `toolchain status` shows the cocotb version
  - the PE, ELF and Mach-O dependency closure keeps everything the smoke tests load (no missing-DLL/dylib/so failures)
  - cocotb on Icarus, SV benches on Icarus, the stdin harness and the Cu blinky flow pass on all four platforms
  - Verilator SV bench and harness pass where the runner has a compiler (MSYS2 g++ on Windows); cocotb+Verilator on Windows reports `Errored` with the "unsupported by cocotb on Windows" reason
  - cancelling a long-running simulation kills the whole process tree (including `vvp` grandchildren) on Windows and unix
- **CLI:** `alchitry toolchain status|install|update --check|use|remove` against a temp store.
- **Manifest:**
  - `counter #(SIZE=4)` port shapes
  - array and struct layouts matching the translator's packing
  - non-integer and constraint-violating params rejected
  - `$is_sim()` is 1 in simulation
- **Python tests:**
  - the three examples above pass on the library `counter` and `edge_detector` and on a template project
  - a failing assert reports `Failed`, with the file, line and traceback
  - a timeout is reported
  - `cocotb.parametrize` produces one report per case
  - `io.in_` works
  - the default run uses Icarus. `--simulator verilator` and `@alchitry.target(simulator="verilator")` switch to Verilator, which passes for `counter` when a compiler exists. With no compiler (forced via `ALCHITRY_CXX`), the result is `Errored` with the reason.
  - an unchanged re-run is a cache hit and skips the build
- **Waveforms:** the FST file exists and contains internal signals such as `D_ctr_q` (checked with the bundled `fst2vcd`, or by parsing the header).
- **SV benches:**
  - the counter bench passes on Icarus (default) and on Verilator
  - `$error`, a failed `assert`, `$fatal` and a missing `$finish` fail with the output captured
  - a compile error is reported as `Errored`
- **CLI:** `alchitry sim <alp>` prints the summary, writes `--report` JSON matching `TestReport`, and exits 1 on any failure.
- **Translator on Icarus:** every vendored example project and the component sweep, translated with `simulation: true`, compile with `iverilog -g2012` with zero errors. `$reverse` of fixed and parameter-dependent arrays and bits still passes the expression and module parity tests.
- **Interactive** (on Icarus by default, and on Verilator when a compiler exists): an Au project with a blinking LED and the reset button is bound from its ACF:
  - duty cycles change over time
  - `Reset(true)` holds the LEDs
  - pause and resume work
  - Io buttons map to `io_button` and reach `io_led`

### Edge Cases
- A design with errors is refused before staging.
- A top inout, `clk_wiz`/PLL usage, or a missing IP sim netlist each give a clear error naming the instance.
- Test param values that violate a constraint are reported as `Errored`.
- A Python exception during import of the test file; a test that never awaits; a test that hangs in simulated time (timeout).
- A crash in the simulator or Python child (for example `os.abort()` in a test) leaves the CLI alive and reports `Errored`.
- Unicode or spaces in project paths (the GPU test project has spaces), on every platform. On Windows, paths written into HDL tool arguments and the manifest use forward slashes.
- Running on an unsupported host (for example Windows arm64) gives a clear `Unsupported` error from `toolchain status` and `alchitry sim`.
- No toolchain installed: `alchitry sim` exits with the `alchitry toolchain install` hint, and `InteractiveSim::start` returns `Missing`.
- A toolchain installed without the `sim` profile (for example `ice40` only) reports which profile is missing.
- Two processes installing at once: the second waits on the store lock or fails clearly.
- A read-only bundled store: `use`/`remove` on it are refused, and updates go to the user store.

### Test Changes
- New:
  - `alchitry_toolchain` tests: toolchain.toml parsing, catalog and fixture sources, store and active switching, the trim closure on a synthetic tree, a sha mismatch, cancel, a smoke failure that keeps the active install, `detect_cxx`, and the real smoke test
  - thin `xtask` tests for the dist layout (bundled and none)
  - `alchitry_sim/tests/*` with fixture projects and their Python and SV tests
  - `python/tests/test_lucid_view.py`
  - example testbenches for the templates
  - a `translate_with` `$is_sim` test in `lucid_sv`
  - `lucid_sv` `$reverse` snapshots without streaming operators, plus a corpus Icarus compile test
- Updated: the `alchitry_build` staging tests (for the refactor) and the `alchitry_project` `.alp` tests (`testFiles`, `FileRole::Test`); `process.rs` tests run on Windows too (a `cmd /c` tree-kill case next to the unix `sh` cases).
- New: `.github/workflows/ci.yml`, plus `alchitry_toolchain` unit tests for `platform.rs` table resolution, PE import closure, overlay wheel unpacking and Windows symlink materialisation.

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

### ✓ Step 24: Lucid-to-SystemVerilog translation and constraint export
Generic parameterized Lucid modules translate to SystemVerilog with a stable Lucid↔SV name map, and format-neutral constraints export to vendor formats.

- Add `module_types` and expression recording to `lucid_analysis`, including generic unknown-parameter handling and tests for expression/type coverage.
- Add `lucid_sv` with Labs-style names, symbolic widths, expression/module/global translation, name-map serialization, diagnostics, corpus translation checks, SV re-analysis and differential width/name-map tests.
- Add ACF `to_xdc`, `to_pcf` and `to_sdc` exports and fixture comparisons; add board toolchain/device metadata needed by builders.

### ✓ Step 25: Vivado/iCEcube2 build pipeline and editor workflows
`alchitry build` prepares and runs supported vendor flows, streams output through the LSP, and is exposed by VS Code.

- Add `alchitry_build` with validation, safe build-directory preparation, source/constraint staging, Vivado and iCEcube2 scripts/processes, cancellation, and timing-summary parsing.
- Add CLI `translate` and `build`, LSP build/output/finished/cancel requests, VS Code build/cancel commands and tool-path settings, and documentation.
- Test script generation and timing parsers; run workspace tests, Clippy, extension compile/package, CLI smoke tests, and vendor-tool builds only in scratch copies where the installed tools are available.

## Simulation

### ✓ Step 26: Tool-manager crate: install, trim, smoke-test and locate
`alchitry_toolchain` can install a pinned OSS CAD release into a versioned store, trimmed to the `sim` and `ice40` profiles, and prove it works with smoke tests. `Toolchain::locate()` finds it, and Verilator availability is detected from the system compiler.

- Create `crates/alchitry_toolchain` with an embedded `toolchain.toml`:
  - the OSS CAD `2026-12-08` pins for windows-x64, linux-x64, linux-arm64 and darwin-arm64, with sha256, size and per-platform layout (`binary_format`, `exe_suffix`, `tool_dirs`, `lib_dirs`, `lib_env`, `python`)
  - the Windows overlay pins: python-build-standalone CPython 3.11.18 `install_only_stripped`, cocotb 2.1.0 `cp311-win_amd64`, and the pure-Python pytest wheel set
  - the optional cocotb pin
  - the `sim` and `ice40` keep-lists and per-platform budgets
- Add the modules:
  - `catalog.rs`: `Release`, `ReleaseSource`, `Pinned`
  - `store.rs`: user, bundled and dev stores, atomic `state.json`, lock file
  - `install.rs`: streamed download with progress, cancel and a sha256 check; extraction into `.staging`; rename into place on success
  - `platform.rs`: `Platform::host()` and `PlatformSpec`
  - `trim.rs`: keep-lists, the `goblin` dependency closure for ELF, Mach-O and PE (ignoring Windows system DLLs), Python pruning (and on Windows, removing the MinGW Python), `*_dbg` removal
  - `overlay.rs`: the Windows standalone CPython and wheel unpacking
  - `shims.rs`: the `verilator` shim (sh or `.cmd`) and the `verilated.mk` `PYTHON3` patch
  - `smoke.rs`: Icarus counter and stdin harness; cocotb on Icarus; Verilator lint, plus cocotb and `--binary --timing` when a compiler exists; the Cu blinky through yosys `read_slang`/`synth_ice40`, `nextpnr-ice40 --hx8k --package cb132`, `icepack` and `icetime`
  - `cxx.rs`: `detect_cxx` (MinGW-only on Windows, Xcode CLT on macOS)
  - `locate.rs`: `Toolchain`, `Missing`, the per-platform environment
- Add Windows Job Object tree-kill and CRLF-tolerant line reading to `alchitry_build/src/process.rs`, with a Windows test.
- Add `xtask` (`toolchain` → `Installer` on `Store::dev()`; `dist --toolchain bundled|none`, `.tar.gz` or `.zip`) and the `.cargo/config.toml` alias.
- Test with a local fixture release source (synthetic tarballs): sha mismatch, cancel, smoke failure keeping the active install, trim closure (synthetic ELF, Mach-O and PE files), Windows symlink materialisation, overlay unpacking, locate order and per-platform env.
- Add `.github/workflows/ci.yml`: an fmt/clippy job, plus a 4-platform matrix running workspace tests, `cargo xtask toolchain` with a cached download, and the toolchain smoke tests, with `ALCHITRY_REQUIRE_TOOLCHAIN=1`.
- Run the real install and smoke test locally on linux-x64 and in CI on the other three platforms. Record the measured per-platform profile sizes in the `toolchain.toml` budgets.

### ✓ Step 27: Toolchain updates, version switching and the `alchitry toolchain` CLI
Users can check for and install newer OSS CAD releases side by side, switch the active version (rollback) and remove old ones, through a CLI that wraps the same API GPUI will use.

- Add `OssCadLatest` (GitHub releases API, asset `digest` sha256, host-triple asset selection; assets without a digest are refused).
- Add `update.rs` (`check_updates`).
- Add store operations: `list`, `set_active` and `remove`, with protections for the active and bundled installs.
- Add `alchitry toolchain status [--json] | install [--release <date>|latest] [--profile ...] | update [--check] | use <id> | remove <id>`, with a progress line and Ctrl-C cancellation.
- Test with fixture sources:
  - newer and up-to-date detection
  - a second install followed by `use` back to the first
  - remove protections
  - a read-only bundled store
  - concurrent-install locking
  - CLI output against a temp store

### ✓ Step 28: Simulation staging, sim manifest, project test files and Icarus-compatible translation
A project can be staged for simulation, and `SimManifest` describes the sources, toolchain paths and Lucid port layouts for any target module and parameters.

- Add `TranslateOptions { simulation }` and `translate_with` to `lucid_sv`; `$is_sim()` translates to `1'b1` in simulation, with a test.
- Replace the streaming operator in `$reverse` output with an explicit reversed concatenation, or a `generate for` temp net when the count depends on a parameter. Keep `expr_parity`/`module_parity`/slang green, and add a corpus test compiling every translated example project with the toolchain's `iverilog -g2012`. Fix any further Icarus incompatibilities it reveals.
- Refactor `alchitry_build` staging into `stage_sources(StageTarget::{Build, Simulation})`, keeping the existing build tests green. Simulation staging adds:
  - the instantiated primitive sim models, plus `glbl.v` for Xilinx
  - IP `sim_sources`
  - clear errors for clock-generating primitives and IP, and for top-level inouts
- Add `testFiles` and `FileRole::Test` to `alchitry_project`; SV test files are analyzed, and all test files are excluded from builds.
- Create `crates/alchitry_sim` with:
  - `stage.rs`
  - `manifest.rs`: target validation through `lucid_analysis` (constraints, required and non-integer params) and `PortShape`/`Layout` in the translator's packing order
  - `report.rs`
- Test manifest shapes for arrays and structs, and the param error cases.

### ✓ Step 29: cocotb Python tests and the `alchitry sim` CLI
`alchitry sim project.alp` runs cocotb Python tests on Icarus (the default) or, when selected and a compiler exists, Verilator. It prints a summary, writes FST waveforms and a JSON report, and exits non-zero on failure.

- Add the pure-Python package `python/alchitry/`:
  - `target`, `lucid` (`LucidView`/`LucidHandle` with array, struct and keyword-alias indexing, signedness and read-modify-write), `clock` and `reset`
  - `runner.py collect|run` on `cocotb_tools.runner`, converting JUnit results to JSON lines
  - `py.typed` and `pyproject.toml`
- Add `py_driver.rs`:
  - the collect, validate, write-manifest, run sequence
  - build-hash caching and `--jobs` groups
  - streamed output, with crashes reported as `Errored`
- Add `simulator.rs`: resolving the simulator (CLI → per-test → `default_simulator` → Icarus) and `require`, so Verilator without a compiler becomes `Errored` with the reason.
- Add `alchitry sim` to `alchitry_cli` (paths or `.alp`, `-k`, `--simulator`, `--trace`, `--out`, `--jobs`, `--report`). It refuses to run when the project has check errors, and prints the install hint when no toolchain is found.
- Add example Python tests for `counter`, `edge_detector` and one template project; add `python/tests/test_lucid_view.py`.
- Add integration tests covering pass/fail/timeout/parametrize, a bit-position loopback, a cache hit, the Icarus default, Verilator opt-in (skipped without a compiler) and forced-missing compiler errors, internal signals in the FST, paths with spaces, cancel killing the whole simulator tree, and cocotb+Verilator on Windows reported as `Errored` with the reason.
- Add these tests and `python/tests` to the CI matrix so they run on all four platforms.

### ✓ Step 30: SystemVerilog testbenches
SV testbench files run through the same `alchitry sim` command and report format, on Icarus by default or on Verilator `--binary --timing`.

- Add `sv_bench.rs`:
  - top detection: the module with no ports
  - the default Icarus `iverilog -g2012` + `vvp -fst` path, filtering the harmless `always_*` constant-select notes
  - the opt-in Verilator `--binary --timing --assert --trace-fst` build and run
  - output and exit-status classification (`$error`, failed `assert`, `$fatal`, missing `$finish`, compile errors)
- Wire SV test files from `testFiles` or paths into `alchitry sim` and its summary and report.
- Add an example counter testbench and failing-bench fixtures, tested on Icarus, and on Verilator when a compiler exists (MSYS2 MinGW g++ on the Windows runner). They run in the CI matrix on all four platforms.

### ✓ Step 31: Interactive board simulation engine
`InteractiveSim` runs a project in real time on a virtual Alchitry board with an optional Io board, for the future GPUI. It uses a crash-isolated SV harness process on Icarus by default, or on Verilator.

- Add `harness.rs`:
  - generates `alchitry_interactive_tb.sv`: a line protocol on stdin/stdout (`I`/`R`/`S`/`X`), a `#`-delay clock loop and per-bit high counters, flushed after each reply
  - builds it with `iverilog -g2012` (default) or `verilator --binary -O2`, cached by content hash
- Add `BoardBinding::from_project`: ACF pin names → ports, through `alchitry_boards` and `ConstraintSet` (clock, reset, LEDs, Io V1/V2 buttons, DIP switches, LEDs and 7-segment display).
- Add `InteractiveSim`: a worker thread with rate pacing, `SimCommand` handling (pause, resume, restart, rate, reset, button, DIP) and `BoardSnapshot` (duty cycles, 7-segment state, achieved rate).
- Test a blinking-LED Au project and an Io button-to-LED project on Icarus, and on Verilator when a compiler exists: duty cycles, reset hold, pause/resume, achieved-rate reporting, and survival when the harness crashes. Run them in the CI matrix, including the Windows stdin/pipe path.