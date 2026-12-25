//! Calyx-backed HLS compiler infrastructure for Lucid V2.
//!
//! This crate embeds Calyx's Rust IR, optimization passes, and an Alchitry-owned
//! synthesizable SystemVerilog primitive library + direct SV emitter so Lucid
//! `hls module`s compile natively across Windows, macOS, and Linux with zero
//! external compiler binaries.

mod compile;
mod primitives;
pub mod spike;
mod verilog;

pub use compile::{
    CompileError, CompileOptions, CompiledHls, CompiledModule, TargetFamily, compile_calyx_source,
    compile_context,
};
pub use primitives::primitive_library_source;
