# alchitry

Pure-Python Lucid helpers and test runner on top of [cocotb](https://www.cocotb.org) 2.x.

## API

- `@alchitry.target(module, *, simulator=None, **params)` selects the simulated module, integer parameters, and optional simulator override for a `@cocotb.test()`.
- `alchitry.lucid(dut)` wraps the DUT's ports under their Lucid names, supporting array indexing, struct member access, Python keyword aliases (`in_`), signedness, and read-modify-write sub-element assignments.
- `alchitry.clock(signal, "100MHz")` starts a cocotb `Clock`.
- `await alchitry.reset(signal, cycles=4, active_low=True, clock=clk)` pulses reset.
- `alchitry.manifest()` returns the parsed `sim_manifest.json` for the active run.

The editor and CLI report ty syntax/type diagnostics and Alchitry-specific testbench errors when Python test files are open or checked.