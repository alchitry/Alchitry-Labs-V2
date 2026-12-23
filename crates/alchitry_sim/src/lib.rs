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

pub(crate) fn hash_include_headers(hash: &mut sha2::Sha256, includes: &[std::path::PathBuf]) {
    use sha2::Digest as _;
    let mut header_files = Vec::new();
    let mut pending: Vec<std::path::PathBuf> = includes.to_vec();
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                pending.push(path);
            } else if ft.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("svh") || ext.eq_ignore_ascii_case("vh")
                    })
            {
                header_files.push(path);
            }
        }
    }
    header_files.sort();
    header_files.dedup();
    for header in header_files {
        if let Ok(bytes) = std::fs::read(&header) {
            hash.update(header.to_string_lossy().as_bytes());
            hash.update(bytes);
        }
    }
}

#[cfg(test)]
pub(crate) fn test_toolchain() -> alchitry_toolchain::Toolchain {
    use std::sync::{Mutex, OnceLock};

    static CACHE: OnceLock<alchitry_toolchain::Toolchain> = OnceLock::new();
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    CACHE
        .get_or_init(|| {
            if let Ok(tc) = alchitry_toolchain::Toolchain::locate() {
                return tc;
            }
            let _guard = ENV_LOCK.lock().unwrap();
            let dir =
                std::env::temp_dir().join(format!("alchitry-sim-fake-tc-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let prev = std::env::var_os("ALCHITRY_TOOLCHAIN");
            // SAFETY: serialized by ENV_LOCK inside OnceLock initialization.
            unsafe {
                std::env::set_var("ALCHITRY_TOOLCHAIN", &dir);
            }
            let tc = alchitry_toolchain::Toolchain::locate()
                .expect("override directory should construct synthetic Toolchain");
            // SAFETY: restoring previous value under ENV_LOCK.
            unsafe {
                match prev {
                    Some(val) => std::env::set_var("ALCHITRY_TOOLCHAIN", val),
                    None => std::env::remove_var("ALCHITRY_TOOLCHAIN"),
                }
            }
            tc
        })
        .clone()
}
