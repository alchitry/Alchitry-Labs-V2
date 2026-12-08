# iCE40 simulation source

- Upstream: <https://github.com/YosysHQ/yosys/blob/0717fcbab0cc904920b29a4791df538d75fd26de/techlibs/ice40/cells_sim.v>
- Pinned commit: `0717fcbab0cc904920b29a4791df538d75fd26de`.
- Source: `cells_sim.v`, copied unmodified from the upstream Yosys repository.
- License: ISC, copied from the upstream `COPYING` file.
- `stubs.v` is generated locally for interface checking; it is not the behavioral simulation model.

To regenerate the analysis stubs, run `python3 crates/alchitry_library/scripts/extract_primitive_stubs.py` from the repository root.