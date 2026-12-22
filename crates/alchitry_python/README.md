# alchitry_python

Bundled `alchitry` Python cocotb helper package and `ty`-backed Python type checker/completion provider for Alchitry Labs testbenches.

## Responsibilities

- **Bundled `alchitry` Python package (`package`):** Embeds the pure-Python `alchitry` cocotb helper package (`alchitry/__init__.py`, `lucid.py`, `runner.py`, `py.typed`) and materializes it on disk (`python_package_dir`, honoring `ALCHITRY_PYTHON_PATH` overrides) for both `ty` type-checking and simulation execution.
- **`ty` LSP checker (`ty_checker`):** Implements `alchitry_project::PythonChecker` via `TyChecker`, managing a persistent `ty` language server subprocess configured with the `alchitry` package path and simulation `site-packages` (`cocotb`) to provide Python syntax/type diagnostics and completions for test files.

## Key Modules

- `src/package.rs` — Embedded `alchitry` Python package extraction and `python_package_dir()`.
- `src/ty_checker.rs` — `TyChecker` implementation of `alchitry_project::PythonChecker`.
- `python/` — Pure-Python `alchitry` cocotb helper sources (`__init__.py`, `lucid.py`, `runner.py`, `py.typed`).

## Workspace Role

Depends on `alchitry_diagnostics`, `alchitry_project`, and `alchitry_toolchain`. Consumed by `alchitry_lsp`, `alchitry_sim`, `alchitry_cli`, and `alchitry_gui`—allowing `alchitry_lsp` to provide Python testbench diagnostics without depending on `alchitry_sim`.
