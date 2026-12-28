//! Calyx-backed HLS compiler infrastructure for Lucid V2.
//!
//! This crate embeds Calyx's Rust IR, optimization passes, and an Alchitry-owned
//! synthesizable SystemVerilog primitive library + direct SV emitter so Lucid
//! `hls module`s compile natively across Windows, macOS, and Linux with zero
//! external compiler binaries.

mod compile;
pub mod hir;
mod lower;
mod primitives;
pub mod schedule;
pub mod spike;
pub mod timing;
mod verilog;

pub use compile::{
    CompileError, CompileOptions, CompiledHls, CompiledModule, TargetFamily, compile_calyx_source,
    compile_context,
};
pub use lower::{CompiledHlsProgram, compile_hls_module, compile_hls_program};
pub use primitives::{float_primitives_sv, primitive_library_source};
pub use schedule::{Bottleneck, BottleneckKind, ScheduleKind, ScheduleReport};
pub use timing::TimingModel;
