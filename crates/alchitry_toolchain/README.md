# alchitry_toolchain

Managed open-source FPGA, simulation, and Python type-checking toolchain downloader, store, and locator.

## Responsibilities

- **Pinned release catalog:** Embeds `toolchain.toml` specifying pinned releases, platform URLs, SHA-256 checksums, binary layouts, and trimming rules for OSS CAD Suite (`sim`, `ice40`), openXC7 (`artix7`), and Astral `ty`.
- **Installation & trimming:** Downloads, verifies SHA-256 digests, extracts, trims unneeded files/libraries (inspecting ELF/Mach-O/PE dependencies via `goblin`), generates launcher shims (`shims`), and atomically activates toolchains with file locking (`fs4`) and cancellation/progress callbacks (`Installer`, `CancelToken`, `Progress`).
- **Toolchain store & discovery:** Manages multiple installed versions, active pointers, and user/dev store locations (`Store`, `OpenXc7Store`, `TyStore`), locates individual tools (`Toolchain::locate`, `Tool`, `require`), and supports overlay/profile checks (`Profile`: `Sim`, `Ice40`, `Artix7`).
- **Auxiliary tool management:**
  - `openxc7` — Open-source Xilinx Artix-7 toolchain installation and discovery.
  - `ty` — Managed `ty` Python type checker installation and discovery (used for Python testbench checking).
  - `cxx` — Host C++ compiler detection (`detect_cxx`) needed for Verilator builds.
- **Verification & updates:** Runs post-install tool smoke tests (`SmokeReport`, `SmokeResult`) and checks for newer upstream OSS CAD releases (`check_updates`).

## Key Modules

- `src/catalog.rs`, `src/platform.rs`, `toolchain.toml` — Pinned release definitions, platform specs, and profile metadata.
- `src/install.rs`, `src/trim.rs`, `src/shims.rs`, `src/overlay.rs` — Archive fetching, verification, trimming, and shim creation.
- `src/store.rs`, `src/locate.rs` — Versioned on-disk store, install locks, and tool path resolution.
- `src/openxc7.rs`, `src/ty.rs`, `src/cxx.rs` — openXC7, `ty`, and host C++ toolchain support.
- `src/smoke.rs`, `src/update.rs` — Smoke tests and upstream update checks.

## Workspace Role

Standalone infrastructure crate with no internal workspace dependencies. Consumed by `alchitry_build`, `alchitry_sim`, `alchitry_cli`, `alchitry_gui`, and `xtask` to install and locate open-source build/simulation tools.
