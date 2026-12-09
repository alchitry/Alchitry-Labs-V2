use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CxxStatus {
    Available {
        cxx: PathBuf,
        make: PathBuf,
        version: String,
    },
    Missing {
        reason: String,
    },
}

static PROBE_ID: AtomicU64 = AtomicU64::new(0);

pub fn detect_cxx() -> CxxStatus {
    let cxx_candidates = candidates("ALCHITRY_CXX", "CXX", compiler_names());
    let make_candidates = candidates("ALCHITRY_MAKE", "MAKE", make_names());
    let make = make_candidates.iter().find_map(resolve_command);
    let Some(make) = make else {
        return CxxStatus::Missing {
            reason: missing_make_reason(),
        };
    };
    for cxx in cxx_candidates {
        let Some(cxx) = resolve_command(&cxx) else {
            continue;
        };
        if !is_supported_compiler(&cxx) || !supports_cxx20(&cxx) {
            continue;
        }
        let version = Command::new(&cxx)
            .arg("--version")
            .output()
            .ok()
            .map(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .unwrap_or_default();
        return CxxStatus::Available { cxx, make, version };
    }
    CxxStatus::Missing {
        reason: missing_compiler_reason(),
    }
}

fn candidates<const N: usize>(
    override_var: &str,
    standard_var: &str,
    names: [&str; N],
) -> Vec<PathBuf> {
    if let Some(value) = env::var_os(override_var) {
        return vec![PathBuf::from(value)];
    }
    if let Some(value) = env::var_os(standard_var) {
        return vec![PathBuf::from(value)];
    }
    names.into_iter().map(PathBuf::from).collect()
}

#[cfg(windows)]
const fn compiler_names() -> [&'static str; 2] {
    ["g++", "clang++"]
}

#[cfg(not(windows))]
const fn compiler_names() -> [&'static str; 3] {
    ["c++", "g++", "clang++"]
}

#[cfg(windows)]
const fn make_names() -> [&'static str; 2] {
    ["make", "mingw32-make"]
}

#[cfg(not(windows))]
const fn make_names() -> [&'static str; 2] {
    ["make", "gmake"]
}

/// Resolves a command to an absolute path, skipping the toolchain's own `make` shim so the
/// shim can never end up calling itself.
fn resolve_command(command: &PathBuf) -> Option<PathBuf> {
    if command.components().count() > 1 || command.is_absolute() {
        return (command.is_file() && !is_toolchain_shim(command)).then(|| command.clone());
    }
    let mut names = vec![command.as_os_str().to_owned()];
    if cfg!(windows) {
        for extension in [".exe", ".cmd", ".bat", ".com"] {
            let mut name = command.as_os_str().to_owned();
            name.push(extension);
            names.push(name);
        }
    }
    env::split_paths(&env::var_os("PATH").unwrap_or_default()).find_map(|directory| {
        names.iter().find_map(|name| {
            let candidate = directory.join(name);
            (candidate.is_file() && !is_toolchain_shim(&candidate)).then_some(candidate)
        })
    })
}

fn is_toolchain_shim(path: &PathBuf) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.len() < 4096)
        && fs::read(path)
            .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains("ALCHITRY_MAKE_REAL"))
}

fn is_supported_compiler(_cxx: &PathBuf) -> bool {
    #[cfg(not(windows))]
    return true;
    #[cfg(windows)]
    {
        let output = Command::new(_cxx).arg("-dumpmachine").output();
        output.is_ok_and(|output| {
            let target = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
            target.contains("mingw") || target.contains("w64")
        })
    }
}

fn supports_cxx20(cxx: &PathBuf) -> bool {
    let id = PROBE_ID.fetch_add(1, Ordering::Relaxed);
    let path = env::temp_dir().join(format!(
        "alchitry-cxx-probe-{}-{id}.cpp",
        std::process::id()
    ));
    let source = b"#include <coroutine>\nstruct task { struct promise_type { task get_return_object(){return{};} std::suspend_never initial_suspend() noexcept{return{};} std::suspend_never final_suspend() noexcept{return{};} void return_void(){} void unhandled_exception(){} }; }; task probe(){co_return;} int main(){probe();}\n";
    if fs::write(&path, source).is_err() {
        return false;
    }
    let mut command = Command::new(cxx);
    command
        .arg("-std=c++20")
        .arg("-fsyntax-only")
        .arg(&path)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let available = command.status().is_ok_and(|status| status.success());
    let _ = fs::remove_file(path);
    available
}

fn missing_compiler_reason() -> String {
    if cfg!(windows) {
        "Verilator needs a MinGW-w64 C++20 compiler and make; install MSYS2 UCRT64 or w64devkit, or set ALCHITRY_CXX and ALCHITRY_MAKE (MSVC is not supported).".to_owned()
    } else if cfg!(target_os = "macos") {
        "Verilator needs a C++20 compiler and make; install the Xcode Command Line Tools with `xcode-select --install`, or set ALCHITRY_CXX.".to_owned()
    } else {
        "Verilator needs a C++20 compiler and make; install g++/clang++ and make, or set ALCHITRY_CXX and ALCHITRY_MAKE.".to_owned()
    }
}

fn missing_make_reason() -> String {
    if cfg!(windows) {
        "Verilator needs make; install MinGW-w64 make from MSYS2 UCRT64 or w64devkit, or set ALCHITRY_MAKE.".to_owned()
    } else {
        "Verilator needs make; install GNU make, or set ALCHITRY_MAKE.".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::{CxxStatus, detect_cxx};

    #[test]
    fn missing_override_is_reported_without_panicking() {
        let old_cxx = env::var_os("ALCHITRY_CXX");
        let old_make = env::var_os("ALCHITRY_MAKE");
        unsafe { env::set_var("ALCHITRY_CXX", "/does/not/exist/alchitry-cxx") };
        unsafe { env::set_var("ALCHITRY_MAKE", "/does/not/exist/alchitry-make") };
        let result = detect_cxx();
        if let Some(old) = old_cxx {
            unsafe { env::set_var("ALCHITRY_CXX", old) };
        } else {
            unsafe { env::remove_var("ALCHITRY_CXX") };
        }
        if let Some(old) = old_make {
            unsafe { env::set_var("ALCHITRY_MAKE", old) };
        } else {
            unsafe { env::remove_var("ALCHITRY_MAKE") };
        }
        assert!(matches!(result, CxxStatus::Missing { .. }));
    }
}
