# Xilinx Unisim source

- Upstream: <https://github.com/Xilinx/XilinxUnisimLibrary>
- Pinned commit: `1c8e05fd1e9a79ceb8b996a0996674122eed086f` (2020.1 release)
- Source paths: the upstream `verilog/src/unisims/*.v` Verilog models and `verilog/src/glbl.v`.
- License: Apache-2.0, copied from the upstream `LICENSE` file.
- The complete upstream Verilog model set is retained for reference and reproducible interface-stub generation. `stubs.v` is generated locally and is not an upstream simulation model.

The upstream model files are unmodified. To regenerate the analysis stubs, run `python3 crates/alchitry_library/scripts/extract_primitive_stubs.py` from the repository root.