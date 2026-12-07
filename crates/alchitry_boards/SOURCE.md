# Board and pinout data provenance

- `src/pins/*.rs` pin mappings and converter metadata are mechanically transcribed from Alchitry Labs V2 commit `c1524e1`, under `src/main/kotlin/com/alchitry/labs2/hardware/pinout/`.
- IO-standard metadata is transcribed from `src/main/kotlin/com/alchitry/labs2/parsers/acf/types/{IoStandard,PinDirection,PinSlew}.kt` at the same commit.
- Board names, FPGA part strings, and aliases are from `com.alchitry.hardware.Board` in the exact `com.alchitry:Alchitry-Interface:1.0.3` dependency declared by that Labs commit.
- Pin arrays were generated once from the upstream Kotlin enums; the resulting Rust arrays are checked in and no build-time generation is used.