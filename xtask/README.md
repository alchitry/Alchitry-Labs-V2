# xtask

Cargo workspace automation binary (`cargo xtask ...`) for developer toolchain setup and release packaging.

## Responsibilities

- **Local dev toolchain installation (`cargo xtask toolchain`):** Installs pinned OSS CAD Suite releases (and openXC7 when the `artix7` profile is selected) into the repository's development toolchain store (`Store::dev()`, `OpenXc7Store::dev()`) with support for `--release <date|latest>`, `--profile <sim,ice40,artix7>`, `--force`, `--no-activate`, progress output, and `Ctrl-C` cancellation.
- **CLI release packaging (`cargo xtask dist`):** Builds `alchitry_cli` (`alchitry` / `alchitry.exe`) in `--release` mode and packages it under `dist/` as a host-triple-named `.tar.gz` (Unix) or `.zip` (Windows) archive.

## Key Modules

- `src/main.rs` — Command-line dispatch (`toolchain`, `dist`), archive builders (`tar.gz` / `zip`), and terminal download progress reporter.

## Workspace Role

Developer and CI utility crate depending on `alchitry_toolchain`. Not shipped as part of the end-user binaries.
