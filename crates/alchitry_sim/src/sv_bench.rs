use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use alchitry_build::BuildError;
use alchitry_diagnostics::FileId;
use alchitry_toolchain::Toolchain;
use sha2::{Digest, Sha256};
use sv_adapter::{SvOptions, SvSource, analyze};

use crate::{
    SimOptions, Simulator, StagedDesign, TestReport, TestStatus, Trace,
    sim_runner::{
        SimBackend, SimCompileConfig, SimCompileError, compile_and_run_sim, posix_path,
        sanitize_slug,
    },
    simulator::{require, resolve_simulator},
};

pub fn detect_sv_bench_top(bench: &Path, text: &str) -> Result<String, String> {
    let source = SvSource {
        file: FileId(0),
        path: bench.to_path_buf(),
        text: text.to_owned(),
    };
    let analysis = analyze(
        &[source],
        &[],
        &SvOptions {
            lint: false,
            known_modules: Vec::new(),
        },
    );
    let portless: Vec<String> = analysis
        .modules
        .iter()
        .filter(|module| module.ports.is_empty())
        .map(|module| module.name.clone())
        .collect();
    if let Some(stem) = bench.file_stem().and_then(|stem| stem.to_str())
        && let Some(exact) = portless.iter().find(|name| name.as_str() == stem)
    {
        return Ok(exact.clone());
    }
    if let Some(last) = portless.last() {
        return Ok(last.clone());
    }
    if !analysis.modules.is_empty() {
        return Err(format!(
            "no portless top module found in SystemVerilog testbench {}",
            bench.display()
        ));
    }
    // Fall back to a simple scan so syntax errors still reach the simulator compiler.
    if let Some(name) = scan_portless_module_name(text) {
        return Ok(name);
    }
    Err(format!(
        "no module definition found in SystemVerilog testbench {}",
        bench.display()
    ))
}

fn scan_portless_module_name(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("module") else {
            continue;
        };
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let rest = rest.trim_start();
        let name: String = rest
            .chars()
            .take_while(|character| *character == '_' || character.is_ascii_alphanumeric())
            .collect();
        if !name.is_empty() {
            return Some(name);
        }
    }
    None
}

pub fn run_sv_bench(
    staged: &StagedDesign,
    bench: &Path,
    toolchain: &Toolchain,
    options: &SimOptions,
) -> TestReport {
    let cancelled = AtomicBool::new(false);
    run_sv_bench_with_cancel(staged, bench, toolchain, options, &cancelled)
}

pub fn run_sv_bench_with_cancel(
    staged: &StagedDesign,
    bench: &Path,
    toolchain: &Toolchain,
    options: &SimOptions,
    cancelled: &AtomicBool,
) -> TestReport {
    let bench_name = bench
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("sv_bench")
        .to_owned();

    let text = match fs::read_to_string(bench) {
        Ok(text) => text,
        Err(error) => {
            return errored(
                bench,
                &bench_name,
                format!("failed to read testbench {}: {error}", bench.display()),
                String::new(),
            );
        }
    };

    let top = match detect_sv_bench_top(bench, &text) {
        Ok(top) => top,
        Err(error) => return errored(bench, &bench_name, error, String::new()),
    };

    let simulator = resolve_simulator(options.simulator, None, options.default_simulator);
    if let Err(reason) = require(simulator, toolchain, false) {
        return errored(bench, &top, reason, String::new());
    }

    if let Err(error) = fs::create_dir_all(&options.out_dir) {
        return errored(
            bench,
            &top,
            format!(
                "failed to create simulation output directory {}: {error}",
                options.out_dir.display()
            ),
            String::new(),
        );
    }

    let hash = bench_hash(&staged.sources, bench, &text, simulator, options.trace);
    let slug = sanitize_slug(&format!("{top}_{}", &hash[..12]));
    let wave_path = match options.trace {
        Trace::Fst => Some(
            options
                .out_dir
                .join("waves")
                .join(sanitize_slug(&bench_name))
                .join(format!("{slug}.fst")),
        ),
        Trace::Vcd => Some(
            options
                .out_dir
                .join("waves")
                .join(sanitize_slug(&bench_name))
                .join(format!("{slug}.vcd")),
        ),
        Trace::None => None,
    };
    if let Some(wave) = &wave_path
        && let Some(parent) = wave.parent()
        && let Err(error) = fs::create_dir_all(parent)
    {
        return errored(
            bench,
            &top,
            format!(
                "failed to create waveform directory {}: {error}",
                parent.display()
            ),
            String::new(),
        );
    }

    let (run_top, all_sources, backend) = match simulator {
        Simulator::Icarus => {
            let build_dir = options.out_dir.join("sv_bench").join("icarus").join(&slug);
            if let Err(error) = fs::create_dir_all(&build_dir) {
                return errored(
                    bench,
                    &top,
                    format!("failed to create build directory: {error}"),
                    String::new(),
                );
            }

            let mut all_sources = staged.sources.clone();
            all_sources.push(bench.to_path_buf());
            let mut extra_toplevels = Vec::new();
            if let Some(wave) = &wave_path {
                let dump_sv = build_dir.join("alchitry_sv_dump.sv");
                let content = format!(
                    "module alchitry_sv_dump;\n    initial begin\n        $dumpfile(\"{}\");\n        $dumpvars(0, {top});\n    end\nendmodule\n",
                    posix_path(wave)
                );
                if let Err(error) = fs::write(&dump_sv, content) {
                    return errored(
                        bench,
                        &top,
                        format!("failed to write Icarus dump module: {error}"),
                        String::new(),
                    );
                }
                extra_toplevels.push("alchitry_sv_dump".to_owned());
                all_sources.push(dump_sv);
            }
            extra_toplevels.extend(staged.extra_toplevels.iter().cloned());

            let backend = SimBackend::Icarus {
                extra_toplevels,
                vvp_output: build_dir.join(format!("{top}.vvp")),
                vvp_fst: options.trace == Trace::Fst,
                filter_harmless: true,
            };
            (top.clone(), all_sources, backend)
        }
        Simulator::Verilator => {
            let preferred_dir = options
                .out_dir
                .join("sv_bench")
                .join("verilator")
                .join(&slug);
            let build_dir = verilator_safe_dir(&preferred_dir, &hash);
            if let Err(error) = fs::create_dir_all(&build_dir) {
                return errored(
                    bench,
                    &top,
                    format!("failed to create Verilator build directory: {error}"),
                    String::new(),
                );
            }

            let mut all_sources = staged.sources.clone();
            all_sources.push(bench.to_path_buf());
            let run_top = if let Some(wave) = &wave_path {
                let dump_sv = build_dir.join("alchitry_sv_dump.sv");
                let content = format!(
                    "module alchitry_sv_dump;\n    {top} tb();\n    initial begin\n        $dumpfile(\"{}\");\n        $dumpvars(0, tb);\n    end\nendmodule\n",
                    posix_path(wave)
                );
                if let Err(error) = fs::write(&dump_sv, content) {
                    return errored(
                        bench,
                        &top,
                        format!("failed to write Verilator dump wrapper: {error}"),
                        String::new(),
                    );
                }
                all_sources.push(dump_sv);
                "alchitry_sv_dump".to_owned()
            } else {
                top.clone()
            };

            let backend = SimBackend::Verilator {
                build_dir,
                trace: options.trace,
                jobs: options.jobs,
                assert: true,
                optimize: false,
            };
            (run_top, all_sources, backend)
        }
    };

    let config = SimCompileConfig {
        toolchain,
        top_module: &run_top,
        sources: &all_sources,
        backend,
    };
    let run_output = match compile_and_run_sim(&config, cancelled) {
        Ok(output) => output,
        Err(error) => return compile_error_report(bench, &top, error),
    };

    let output = match run_output.simulator {
        Simulator::Icarus => combine_output(&run_output.compile_lines, &run_output.run_lines),
        Simulator::Verilator => combine_output(&[], &run_output.run_lines),
    };
    let waveform = wave_path
        .as_deref()
        .filter(|path| path.is_file())
        .map(Path::to_path_buf);

    classify_run(
        run_output.simulator,
        bench,
        &top,
        run_output.run_result,
        run_output.wall_ms,
        output,
        waveform,
    )
}

fn compile_error_report(bench: &Path, top: &str, error: SimCompileError) -> TestReport {
    match error {
        SimCompileError::StageCreateDir { error } => errored(
            bench,
            top,
            format!("failed to stage space-free sources for Verilator: {error}"),
            String::new(),
        ),
        SimCompileError::StageCopy { src, error } => errored(
            bench,
            top,
            format!("failed to copy {} for Verilator: {error}", src.display()),
            String::new(),
        ),
        SimCompileError::Cancelled { output_lines } => errored(
            bench,
            top,
            "simulation cancelled".to_owned(),
            output_lines.join("\n"),
        ),
        SimCompileError::ToolExec {
            simulator,
            error,
            output_lines,
        } => {
            let tool = match simulator {
                Simulator::Icarus => "iverilog",
                Simulator::Verilator => "Verilator",
            };
            errored(
                bench,
                top,
                format!("failed to run {tool}: {error}"),
                output_lines.join("\n"),
            )
        }
        SimCompileError::NonZeroExit {
            simulator,
            status,
            output_lines,
        } => {
            let label = match simulator {
                Simulator::Icarus => "Icarus",
                Simulator::Verilator => "Verilator",
            };
            errored(
                bench,
                top,
                format!("{label} compilation failed with status {status}"),
                output_lines.join("\n"),
            )
        }
    }
}

fn classify_run(
    simulator: Simulator,
    bench: &Path,
    top: &str,
    run_result: Result<std::process::ExitStatus, BuildError>,
    wall_ms: u64,
    output: String,
    waveform: Option<PathBuf>,
) -> TestReport {
    let status = match run_result {
        Ok(status) => status,
        Err(BuildError::Cancelled) => {
            return TestReport {
                file: bench.to_path_buf(),
                name: top.to_owned(),
                status: TestStatus::Errored,
                message: Some("simulation cancelled".to_owned()),
                traceback: None,
                location: None,
                sim_time_ps: 0,
                wall_ms,
                waveform,
                output,
            };
        }
        Err(error) => {
            return TestReport {
                file: bench.to_path_buf(),
                name: top.to_owned(),
                status: TestStatus::Errored,
                message: Some(format!("failed to run testbench executable: {error}")),
                traceback: None,
                location: None,
                sim_time_ps: 0,
                wall_ms,
                waveform,
                output,
            };
        }
    };

    let sim_time_ps = parse_sim_time_ps(simulator, &output);
    let first_error = find_failure_line(&output);
    let reached_finish = match simulator {
        Simulator::Icarus => output.contains("$finish called"),
        Simulator::Verilator => {
            output.contains("Verilog $finish") || output.contains("Verilator: $finish at")
        }
    };

    if let Some(error_line) = first_error {
        return TestReport {
            file: bench.to_path_buf(),
            name: top.to_owned(),
            status: TestStatus::Failed,
            message: Some(error_line),
            traceback: None,
            location: None,
            sim_time_ps,
            wall_ms,
            waveform,
            output,
        };
    }

    if !status.success() {
        return TestReport {
            file: bench.to_path_buf(),
            name: top.to_owned(),
            status: TestStatus::Failed,
            message: Some(format!("testbench exited with status {status}")),
            traceback: None,
            location: None,
            sim_time_ps,
            wall_ms,
            waveform,
            output,
        };
    }

    if !reached_finish {
        return TestReport {
            file: bench.to_path_buf(),
            name: top.to_owned(),
            status: TestStatus::Failed,
            message: Some("testbench exited without calling $finish".to_owned()),
            traceback: None,
            location: None,
            sim_time_ps,
            wall_ms,
            waveform,
            output,
        };
    }

    TestReport {
        file: bench.to_path_buf(),
        name: top.to_owned(),
        status: TestStatus::Passed,
        message: None,
        traceback: None,
        location: None,
        sim_time_ps,
        wall_ms,
        waveform,
        output,
    }
}

fn find_failure_line(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("ERROR:")
            || trimmed.starts_with("FATAL:")
            || trimmed.contains("%Error")
            || trimmed.contains("%Fatal")
            || trimmed.contains("Assertion failed")
        {
            return Some(trimmed.to_owned());
        }
    }
    None
}

fn parse_sim_time_ps(simulator: Simulator, output: &str) -> u64 {
    match simulator {
        Simulator::Icarus => {
            // e.g. `...: $finish called at 10000 (1ps)`
            for line in output.lines() {
                if let Some((_, tail)) = line.split_once("$finish called at ") {
                    let digits: String = tail
                        .chars()
                        .take_while(|character| character.is_ascii_digit())
                        .collect();
                    if let Ok(value) = digits.parse::<u64>() {
                        if tail.contains("(1ns)") {
                            return value.saturating_mul(1_000);
                        }
                        if tail.contains("(1us)") {
                            return value.saturating_mul(1_000_000);
                        }
                        if tail.contains("(1ms)") {
                            return value.saturating_mul(1_000_000_000);
                        }
                        if tail.contains("(1s)") {
                            return value.saturating_mul(1_000_000_000_000);
                        }
                        return value;
                    }
                }
            }
            0
        }
        Simulator::Verilator => {
            // e.g. `- Verilator: $finish at 10ns; walltime ...`
            for line in output.lines() {
                if let Some((_, tail)) = line.split_once("Verilator: $finish at ") {
                    let token = tail.split(';').next().unwrap_or("").trim();
                    let digits: String = token
                        .chars()
                        .take_while(|character| character.is_ascii_digit())
                        .collect();
                    let unit = &token[digits.len()..];
                    if let Ok(value) = digits.parse::<u64>() {
                        return match unit {
                            "ps" => value,
                            "ns" => value.saturating_mul(1_000),
                            "us" => value.saturating_mul(1_000_000),
                            "ms" => value.saturating_mul(1_000_000_000),
                            "s" => value.saturating_mul(1_000_000_000_000),
                            _ => value,
                        };
                    }
                }
            }
            0
        }
    }
}

fn combine_output(compile_lines: &[String], run_lines: &[String]) -> String {
    let mut parts = Vec::new();
    if !compile_lines.is_empty() {
        parts.push(compile_lines.join("\n"));
    }
    if !run_lines.is_empty() {
        parts.push(run_lines.join("\n"));
    }
    parts.join("\n")
}

fn verilator_safe_dir(preferred: &Path, hash: &str) -> PathBuf {
    if !preferred.to_string_lossy().contains(' ') {
        return preferred.to_path_buf();
    }
    let temp = std::env::temp_dir()
        .join("alchitry-verilator-svb")
        .join(&hash[..16]);
    if !temp.to_string_lossy().contains(' ') {
        return temp;
    }
    preferred.to_path_buf()
}

fn bench_hash(
    sources: &[PathBuf],
    bench: &Path,
    bench_text: &str,
    simulator: Simulator,
    trace: Trace,
) -> String {
    let mut hash = Sha256::new();
    for source in sources {
        if let Ok(bytes) = fs::read(source) {
            hash.update(bytes);
        }
    }
    hash.update(bench.to_string_lossy().as_bytes());
    hash.update(bench_text.as_bytes());
    hash.update([simulator as u8, trace as u8]);
    let digest = hash.finalize();
    crate::digest_hex(&digest[..])
}

fn errored(bench: &Path, name: &str, message: String, output: String) -> TestReport {
    TestReport {
        file: bench.to_path_buf(),
        name: name.to_owned(),
        status: TestStatus::Errored,
        message: Some(message),
        traceback: None,
        location: None,
        sim_time_ps: 0,
        wall_ms: 0,
        waveform: None,
        output,
    }
}
