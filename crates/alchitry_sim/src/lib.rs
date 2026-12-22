mod error;
mod harness;
mod interactive;
mod manifest;
mod py_driver;
mod report;
mod run;
mod sim_runner;
mod simulator;
mod stage;
mod sv_bench;

pub use alchitry_waveform as waveform;

pub(crate) fn digest_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut hex, "{byte:02x}").unwrap();
    }
    hex
}

pub use alchitry_python::{TyChecker, python_package_dir};
pub use alchitry_waveform::{
    BitState, Layout, LoadedWaveform, PortShape, ScopeStyle, SignalRole, SignalValueKind,
    Transition, ValueRadix, WaveGroup, WaveSignal, WaveformLoadOptions, format_time_ps,
    load_waveform,
};
pub use error::SimError;
pub use harness::{BuiltHarness, build_harness, generate_harness_sv};
pub use interactive::{
    BitRef, BoardBinding, BoardSnapshot, InteractiveSim, IoBinding, IoSnapshot, PortDecl,
    SimCommand,
};
pub use lucid_sv::NameMap;
pub use manifest::{
    ManifestBuilder, SimManifest, SimTarget, Simulator, TestRef, ToolchainPaths, Trace,
};
pub use py_driver::{
    PyDriverEvent, python_command, run_python_tests, run_python_tests_with_cancel,
};
pub use report::{RunSummary, TestKind, TestReport, TestStatus};
pub use run::{
    SimulationEvent, SimulationRequest, run_project_tests, run_project_tests_with_cancel,
};
pub use simulator::{SimOptions, parse_simulator, require, resolve_simulator};
pub use stage::{StagedDesign, stage};
pub use sv_bench::{detect_sv_bench_top, run_sv_bench, run_sv_bench_with_cancel};
