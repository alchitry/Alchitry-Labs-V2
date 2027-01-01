use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Instant,
};

use alchitry_toolchain::{
    Tool, Toolchain,
    process::{OutputStream, ProcessError, run_split},
};

use crate::{Simulator, Trace};

static FST_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII guard for a short, per-invocation temp directory used to isolate
/// Windows `TMP`/`TEMP` for FST writers (Icarus `vvp -fst` and Verilator
/// `--trace-fst`).
///
/// Under MinGW, `fstapi.c` creates scratch files with `GetTempPath()` +
/// `GetTempFileName(..., "FSTW", 0, ...)` followed by `unlink()` + `fopen()`.
/// Concurrent processes sharing `%TMP%`/`%TEMP%` within the same 15.6ms
/// Windows tick can collide on the same `FSTxxxx.tmp` filename, causing
/// `fstWriterCreate()` to fail with `Unable to open ... .fst for output.`.
struct FstTempDir(PathBuf);

impl FstTempDir {
    fn create() -> std::io::Result<Self> {
        let base = std::env::temp_dir();
        for _ in 0..16 {
            let seq = FST_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!("alch-fst-{}-{seq}", std::process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "unable to allocate unique FST temp directory",
        ))
    }

    fn apply_to(&self, cmd: &mut Command) {
        cmd.env("TMP", &self.0).env("TEMP", &self.0);
    }
}

impl Drop for FstTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const HARMLESS_ICARUS_MARKER: &str =
    "sorry: constant selects in always_* processes are not currently supported";

pub(crate) const VERILATOR_WARN_FLAGS: &[&str] = &[
    "-Wno-TIMESCALEMOD",
    "-Wno-WIDTH",
    "-Wno-WIDTHEXPAND",
    "-Wno-WIDTHTRUNC",
    "-Wno-UNOPTFLAT",
    "-Wno-INITIALDLY",
    "-Wno-BLKANDNBLK",
    "-Wno-CASEINCOMPLETE",
    "-Wno-LATCH",
    "-Wno-PINMISSING",
    "-Wno-MULTIDRIVEN",
    "-Wno-COMBDLY",
    "-Wno-UNUSEDSIGNAL",
    "-Wno-UNUSEDPARAM",
    "-Wno-PINCONNECTEMPTY",
    "-Wno-SYNCASYNCNET",
    "-Wno-DECLFILENAME",
    "-Wno-GENUNNAMED",
    "-Wno-IMPLICIT",
    "-Wno-ASSIGNDLY",
    "-Wno-STMTDLY",
];

#[derive(Clone, Debug)]
pub(crate) enum SimBackend {
    Icarus {
        extra_toplevels: Vec<String>,
        vvp_output: PathBuf,
        vvp_fst: bool,
        filter_harmless: bool,
    },
    Verilator {
        build_dir: PathBuf,
        trace: Trace,
        jobs: usize,
        assert: bool,
        optimize: bool,
    },
}

pub(crate) struct SimCompileConfig<'a> {
    pub toolchain: &'a Toolchain,
    pub top_module: &'a str,
    pub sources: &'a [PathBuf],
    pub includes: &'a [PathBuf],
    pub defines: &'a [(String, String)],
    pub backend: SimBackend,
}

#[derive(Debug)]
pub(crate) struct CompiledSim {
    pub simulator: Simulator,
    pub artifact: PathBuf,
    pub compile_lines: Vec<String>,
    vvp_fst: bool,
    uses_fst: bool,
    filter_harmless: bool,
}

#[derive(Debug)]
pub(crate) struct SimRunOutput {
    pub simulator: Simulator,
    pub compile_lines: Vec<String>,
    pub run_lines: Vec<String>,
    pub run_result: Result<ExitStatus, ProcessError>,
    pub wall_ms: u64,
}

#[derive(Debug)]
pub(crate) enum SimCompileError {
    StageCreateDir {
        error: std::io::Error,
    },
    StageCopy {
        src: PathBuf,
        error: std::io::Error,
    },
    Cancelled {
        output_lines: Vec<String>,
    },
    ToolExec {
        simulator: Simulator,
        error: ProcessError,
        output_lines: Vec<String>,
    },
    NonZeroExit {
        simulator: Simulator,
        status: ExitStatus,
        output_lines: Vec<String>,
    },
}

pub(crate) fn posix_path(path: &Path) -> String {
    alchitry_toolchain::strip_verbatim_prefix(path)
        .to_string_lossy()
        .replace('\\', "/")
}

pub(crate) fn sanitize_slug(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "bench".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// GNU Make invoked by Verilator cannot handle spaces in source paths, so copy
/// sources into `<build_dir>/_src` with sanitized filenames when any path has a space.
pub(crate) fn stage_space_free_sources(
    sources: &[PathBuf],
    build_dir: &Path,
) -> Result<Vec<PathBuf>, SimCompileError> {
    if !sources
        .iter()
        .any(|path| path.to_string_lossy().contains(' '))
    {
        return Ok(sources.to_vec());
    }

    let src_dir = build_dir.join("_src");
    fs::create_dir_all(&src_dir).map_err(|error| SimCompileError::StageCreateDir { error })?;

    let mut staged_paths = Vec::with_capacity(sources.len());
    for (index, src) in sources.iter().enumerate() {
        let name = src
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("source.sv");
        let clean: String = name
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.') {
                    character
                } else {
                    '_'
                }
            })
            .collect();
        let dst = src_dir.join(format!("{index:03}_{clean}"));
        fs::copy(src, &dst).map_err(|error| SimCompileError::StageCopy {
            src: src.clone(),
            error,
        })?;
        staged_paths.push(dst);
    }
    Ok(staged_paths)
}

pub(crate) fn sim_run_command(
    simulator: Simulator,
    artifact: &Path,
    toolchain: &Toolchain,
    vvp_fst: bool,
) -> Command {
    match simulator {
        Simulator::Icarus => {
            let mut cmd = toolchain.command(Tool::Vvp);
            cmd.arg("-n").arg(artifact);
            if vvp_fst {
                cmd.arg("-fst");
            }
            cmd
        }
        Simulator::Verilator => {
            let mut cmd = Command::new(artifact);
            for (key, value) in toolchain.env() {
                cmd.env(key, value);
            }
            cmd
        }
    }
}

pub(crate) fn compile_sim(
    config: &SimCompileConfig<'_>,
    cancelled: &AtomicBool,
) -> Result<CompiledSim, SimCompileError> {
    match &config.backend {
        SimBackend::Icarus {
            extra_toplevels,
            vvp_output,
            vvp_fst,
            filter_harmless,
        } => {
            let mut cmd = config.toolchain.command(Tool::Iverilog);
            cmd.args(["-g2012", "-s", config.top_module]);
            for extra in extra_toplevels {
                cmd.args(["-s", extra]);
            }
            cmd.arg("-o").arg(vvp_output);
            for include in config.includes {
                cmd.arg("-I").arg(posix_path(include));
            }
            for (name, value) in config.defines {
                let key = name.trim();
                if key.is_empty() {
                    continue;
                }
                if value.is_empty() {
                    cmd.arg(format!("-D{key}"));
                } else {
                    cmd.arg(format!("-D{key}={value}"));
                }
            }
            for source in config.sources {
                cmd.arg(posix_path(source));
            }

            let mut compile_lines = Vec::new();
            let status = match run_split(&mut cmd, cancelled, &mut |_, line| {
                if !*filter_harmless || !is_harmless_icarus_line(line) {
                    compile_lines.push(line.to_owned());
                }
            }) {
                Ok(status) => status,
                Err(ProcessError::Cancelled) => {
                    return Err(SimCompileError::Cancelled {
                        output_lines: compile_lines,
                    });
                }
                Err(error) => {
                    return Err(SimCompileError::ToolExec {
                        simulator: Simulator::Icarus,
                        error,
                        output_lines: compile_lines,
                    });
                }
            };
            if !status.success() {
                return Err(SimCompileError::NonZeroExit {
                    simulator: Simulator::Icarus,
                    status,
                    output_lines: compile_lines,
                });
            }

            Ok(CompiledSim {
                simulator: Simulator::Icarus,
                artifact: vvp_output.clone(),
                compile_lines,
                vvp_fst: *vvp_fst,
                uses_fst: *vvp_fst,
                filter_harmless: *filter_harmless,
            })
        }
        SimBackend::Verilator {
            build_dir,
            trace,
            jobs,
            assert,
            optimize,
        } => {
            let final_sources = stage_space_free_sources(config.sources, build_dir)?;

            let mut cmd = config.toolchain.command(Tool::Verilator);
            cmd.args(["--binary", "--timing"]);
            if *assert {
                cmd.arg("--assert");
            }
            if *optimize {
                cmd.arg("-O2");
            }
            cmd.args(["--timescale", "1ns/1ps"]);
            match trace {
                Trace::Fst => {
                    cmd.arg("--trace-fst");
                }
                Trace::Vcd => {
                    cmd.arg("--trace");
                }
                Trace::None => {}
            }
            cmd.args(["-j", &(*jobs).max(1).to_string()])
                .args(["--top-module", config.top_module])
                .arg("--Mdir")
                .arg(posix_path(build_dir))
                .args(VERILATOR_WARN_FLAGS);
            for include in config.includes {
                cmd.arg(format!("-I{}", posix_path(include)));
            }
            for (name, value) in config.defines {
                let key = name.trim();
                if key.is_empty() {
                    continue;
                }
                if value.is_empty() {
                    cmd.arg(format!("-D{key}"));
                } else {
                    cmd.arg(format!("-D{key}={value}"));
                }
            }
            for source in &final_sources {
                cmd.arg(posix_path(source));
            }

            let mut compile_lines = Vec::new();
            let status = match run_split(&mut cmd, cancelled, &mut |_, line| {
                compile_lines.push(line.to_owned());
            }) {
                Ok(status) => status,
                Err(ProcessError::Cancelled) => {
                    return Err(SimCompileError::Cancelled {
                        output_lines: compile_lines,
                    });
                }
                Err(error) => {
                    return Err(SimCompileError::ToolExec {
                        simulator: Simulator::Verilator,
                        error,
                        output_lines: compile_lines,
                    });
                }
            };
            if !status.success() {
                return Err(SimCompileError::NonZeroExit {
                    simulator: Simulator::Verilator,
                    status,
                    output_lines: compile_lines,
                });
            }

            let exe_name = if cfg!(windows) {
                format!("V{}.exe", config.top_module)
            } else {
                format!("V{}", config.top_module)
            };
            Ok(CompiledSim {
                simulator: Simulator::Verilator,
                artifact: build_dir.join(exe_name),
                compile_lines,
                vvp_fst: false,
                uses_fst: matches!(trace, Trace::Fst),
                filter_harmless: false,
            })
        }
    }
}

pub(crate) fn cached_compiled_sim(top_module: &str, backend: &SimBackend) -> CompiledSim {
    match backend {
        SimBackend::Icarus {
            vvp_output,
            vvp_fst,
            filter_harmless,
            ..
        } => CompiledSim {
            simulator: Simulator::Icarus,
            artifact: vvp_output.clone(),
            compile_lines: Vec::new(),
            vvp_fst: *vvp_fst,
            uses_fst: *vvp_fst,
            filter_harmless: *filter_harmless,
        },
        SimBackend::Verilator {
            build_dir, trace, ..
        } => {
            let exe_name = if cfg!(windows) {
                format!("V{top_module}.exe")
            } else {
                format!("V{top_module}")
            };
            CompiledSim {
                simulator: Simulator::Verilator,
                artifact: build_dir.join(exe_name),
                compile_lines: Vec::new(),
                vvp_fst: false,
                uses_fst: matches!(trace, Trace::Fst),
                filter_harmless: false,
            }
        }
    }
}

pub(crate) fn run_compiled_sim(
    compiled: &CompiledSim,
    toolchain: &Toolchain,
    cancelled: &AtomicBool,
) -> SimRunOutput {
    let mut run_cmd = sim_run_command(
        compiled.simulator,
        &compiled.artifact,
        toolchain,
        compiled.vvp_fst,
    );
    let _fst_temp = if cfg!(windows) && compiled.uses_fst {
        match FstTempDir::create() {
            Ok(temp) => {
                temp.apply_to(&mut run_cmd);
                Some(temp)
            }
            Err(_) => None,
        }
    } else {
        None
    };
    if let Some(work_dir) = compiled.artifact.parent()
        && work_dir.is_dir()
    {
        run_cmd.current_dir(work_dir);
    }

    let started = Instant::now();
    let mut run_lines = Vec::new();
    let filter_harmless = compiled.filter_harmless;
    let run_result = run_split(
        &mut run_cmd,
        cancelled,
        &mut |_stream: OutputStream, line| {
            if !filter_harmless || !is_harmless_icarus_line(line) {
                run_lines.push(line.to_owned());
            }
        },
    );
    let wall_ms = started.elapsed().as_millis() as u64;

    SimRunOutput {
        simulator: compiled.simulator,
        compile_lines: compiled.compile_lines.clone(),
        run_lines,
        run_result,
        wall_ms,
    }
}

fn is_harmless_icarus_line(line: &str) -> bool {
    line.contains(HARMLESS_ICARUS_MARKER)
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsStr, fs, path::PathBuf, process::Command};

    use super::{FstTempDir, posix_path, sanitize_slug, stage_space_free_sources};

    #[test]
    fn posix_path_normalizes_backslashes() {
        assert_eq!(
            posix_path(PathBuf::from("a\\b\\c.sv").as_path()),
            "a/b/c.sv"
        );
        assert_eq!(
            posix_path(PathBuf::from(r"\\?\D:\a\b\c.sv").as_path()),
            "D:/a/b/c.sv"
        );
    }

    #[test]
    fn sanitize_slug_strips_spaces_and_symbols() {
        assert_eq!(sanitize_slug("my bench!"), "my_bench");
        assert_eq!(sanitize_slug("___"), "bench");
    }

    #[test]
    fn stage_space_free_sources_passes_through_or_copies_into_src_dir() {
        let dir = std::env::temp_dir().join(format!("alchitry-sim-runner-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let space_dir = dir.join("has spaces");
        fs::create_dir_all(&space_dir).unwrap();

        let clean_src = dir.join("clean.sv");
        fs::write(&clean_src, "module clean; endmodule\n").unwrap();
        let passthrough = stage_space_free_sources(std::slice::from_ref(&clean_src), &dir).unwrap();
        assert_eq!(passthrough, vec![clean_src]);

        let spaced_src = space_dir.join("my design.sv");
        fs::write(&spaced_src, "module spaced; endmodule\n").unwrap();
        let build_dir = dir.join("build");
        let staged = stage_space_free_sources(&[spaced_src], &build_dir).unwrap();
        assert_eq!(staged.len(), 1);
        assert!(staged[0].starts_with(build_dir.join("_src")));
        assert!(!staged[0].to_string_lossy().contains(' '));
        assert_eq!(
            fs::read_to_string(&staged[0]).unwrap(),
            "module spaced; endmodule\n"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fst_temp_dir_isolates_tmp_and_temp_and_cleans_up_on_drop() {
        let first = FstTempDir::create().unwrap();
        let second = FstTempDir::create().unwrap();
        assert_ne!(first.0, second.0);
        assert!(first.0.is_dir());
        assert!(second.0.is_dir());

        let mut cmd = Command::new("vvp");
        first.apply_to(&mut cmd);
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("TMP"), Some(first.0.as_os_str()))));
        assert!(envs.contains(&(OsStr::new("TEMP"), Some(first.0.as_os_str()))));

        let first_path = first.0.clone();
        let second_path = second.0.clone();
        drop(first);
        drop(second);
        assert!(!first_path.exists());
        assert!(!second_path.exists());
    }
}
