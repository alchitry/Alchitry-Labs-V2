use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Instant,
};

use alchitry_build::{
    BuildError,
    process::{OutputStream, run_split},
};
use alchitry_diagnostics::FileId;
use alchitry_toolchain::{Tool, Toolchain};
use sha2::{Digest, Sha256};
use sv_adapter::{SvOptions, SvSource, analyze};

use crate::{
    SimOptions, Simulator, StagedDesign, TestReport, TestStatus, Trace,
    simulator::{require, resolve_simulator},
};

const HARMLESS_ICARUS_MARKER: &str =
    "sorry: constant selects in always_* processes are not currently supported";

const VERILATOR_WARN_FLAGS: &[&str] = &[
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

    match simulator {
        Simulator::Icarus => run_icarus(
            staged,
            bench,
            &top,
            &slug,
            wave_path.as_deref(),
            toolchain,
            options,
            cancelled,
        ),
        Simulator::Verilator => run_verilator(
            staged,
            bench,
            &top,
            &slug,
            &hash,
            wave_path.as_deref(),
            toolchain,
            options,
            cancelled,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_icarus(
    staged: &StagedDesign,
    bench: &Path,
    top: &str,
    slug: &str,
    wave_path: Option<&Path>,
    toolchain: &Toolchain,
    options: &SimOptions,
    cancelled: &AtomicBool,
) -> TestReport {
    let build_dir = options.out_dir.join("sv_bench").join("icarus").join(slug);
    if let Err(error) = fs::create_dir_all(&build_dir) {
        return errored(
            bench,
            top,
            format!("failed to create build directory: {error}"),
            String::new(),
        );
    }

    let mut dump_file = None;
    if let Some(wave) = wave_path {
        let dump_sv = build_dir.join("alchitry_sv_dump.sv");
        let content = format!(
            "module alchitry_sv_dump;\n    initial begin\n        $dumpfile(\"{}\");\n        $dumpvars(0, {top});\n    end\nendmodule\n",
            posix_path(wave)
        );
        if let Err(error) = fs::write(&dump_sv, content) {
            return errored(
                bench,
                top,
                format!("failed to write Icarus dump module: {error}"),
                String::new(),
            );
        }
        dump_file = Some(dump_sv);
    }

    let vvp_output = build_dir.join(format!("{top}.vvp"));
    let mut compile = toolchain.command(Tool::Iverilog);
    compile.args(["-g2012", "-s", top]);
    if dump_file.is_some() {
        compile.args(["-s", "alchitry_sv_dump"]);
    }
    for extra in &staged.extra_toplevels {
        compile.args(["-s", extra]);
    }
    compile.arg("-o").arg(&vvp_output);
    for source in &staged.sources {
        compile.arg(posix_path(source));
    }
    compile.arg(posix_path(bench));
    if let Some(dump_sv) = &dump_file {
        compile.arg(posix_path(dump_sv));
    }

    let mut compile_lines = Vec::new();
    let compile_status = match run_split(&mut compile, cancelled, &mut |_, line| {
        if !is_harmless_icarus_line(line) {
            compile_lines.push(line.to_owned());
        }
    }) {
        Ok(status) => status,
        Err(BuildError::Cancelled) => {
            return errored(
                bench,
                top,
                "simulation cancelled".to_owned(),
                compile_lines.join("\n"),
            );
        }
        Err(error) => {
            return errored(
                bench,
                top,
                format!("failed to run iverilog: {error}"),
                compile_lines.join("\n"),
            );
        }
    };
    if !compile_status.success() {
        return errored(
            bench,
            top,
            format!("Icarus compilation failed with status {compile_status}"),
            compile_lines.join("\n"),
        );
    }

    let mut run_cmd = toolchain.command(Tool::Vvp);
    run_cmd.arg("-n").arg(&vvp_output);
    if options.trace == Trace::Fst {
        run_cmd.arg("-fst");
    }

    let started = Instant::now();
    let mut run_lines = Vec::new();
    let run_result = run_split(
        &mut run_cmd,
        cancelled,
        &mut |_stream: OutputStream, line| {
            if !is_harmless_icarus_line(line) {
                run_lines.push(line.to_owned());
            }
        },
    );
    let wall_ms = started.elapsed().as_millis() as u64;
    let output = combine_output(&compile_lines, &run_lines);
    let waveform = wave_path
        .filter(|path| path.is_file())
        .map(Path::to_path_buf);

    classify_run(
        Simulator::Icarus,
        bench,
        top,
        run_result,
        wall_ms,
        output,
        waveform,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_verilator(
    staged: &StagedDesign,
    bench: &Path,
    top: &str,
    slug: &str,
    hash: &str,
    wave_path: Option<&Path>,
    toolchain: &Toolchain,
    options: &SimOptions,
    cancelled: &AtomicBool,
) -> TestReport {
    let preferred_dir = options
        .out_dir
        .join("sv_bench")
        .join("verilator")
        .join(slug);
    let build_dir = verilator_safe_dir(&preferred_dir, hash);
    if let Err(error) = fs::create_dir_all(&build_dir) {
        return errored(
            bench,
            top,
            format!("failed to create Verilator build directory: {error}"),
            String::new(),
        );
    }

    let mut all_sources = staged.sources.clone();
    all_sources.push(bench.to_path_buf());
    let run_top = if let Some(wave) = wave_path {
        let dump_sv = build_dir.join("alchitry_sv_dump.sv");
        let content = format!(
            "module alchitry_sv_dump;\n    {top} tb();\n    initial begin\n        $dumpfile(\"{}\");\n        $dumpvars(0, tb);\n    end\nendmodule\n",
            posix_path(wave)
        );
        if let Err(error) = fs::write(&dump_sv, content) {
            return errored(
                bench,
                top,
                format!("failed to write Verilator dump wrapper: {error}"),
                String::new(),
            );
        }
        all_sources.push(dump_sv);
        "alchitry_sv_dump".to_owned()
    } else {
        top.to_owned()
    };

    // GNU Make invoked by Verilator cannot handle spaces in source paths either.
    let final_sources = if all_sources
        .iter()
        .any(|path| path.to_string_lossy().contains(' '))
    {
        let src_dir = build_dir.join("_src");
        if let Err(error) = fs::create_dir_all(&src_dir) {
            return errored(
                bench,
                top,
                format!("failed to stage space-free sources for Verilator: {error}"),
                String::new(),
            );
        }
        let mut staged_paths = Vec::with_capacity(all_sources.len());
        for (index, src) in all_sources.iter().enumerate() {
            let name = src
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("source.sv");
            let dst = src_dir.join(format!("{index:03}_{}", sanitize_slug(name)));
            if let Err(error) = fs::copy(src, &dst) {
                return errored(
                    bench,
                    top,
                    format!("failed to copy {} for Verilator: {error}", src.display()),
                    String::new(),
                );
            }
            staged_paths.push(dst);
        }
        staged_paths
    } else {
        all_sources
    };

    let mut compile = toolchain.command(Tool::Verilator);
    compile.args(["--binary", "--timing", "--assert", "--timescale", "1ns/1ps"]);
    match options.trace {
        Trace::Fst => {
            compile.arg("--trace-fst");
        }
        Trace::Vcd => {
            compile.arg("--trace");
        }
        Trace::None => {}
    }
    compile.args(VERILATOR_WARN_FLAGS);
    compile
        .args(["-j", &options.jobs.max(1).to_string()])
        .args(["--top-module", &run_top])
        .arg("--Mdir")
        .arg(posix_path(&build_dir));
    for source in &final_sources {
        compile.arg(posix_path(source));
    }

    let mut compile_lines = Vec::new();
    let compile_status = match run_split(&mut compile, cancelled, &mut |_, line| {
        compile_lines.push(line.to_owned());
    }) {
        Ok(status) => status,
        Err(BuildError::Cancelled) => {
            return errored(
                bench,
                top,
                "simulation cancelled".to_owned(),
                compile_lines.join("\n"),
            );
        }
        Err(error) => {
            return errored(
                bench,
                top,
                format!("failed to run Verilator: {error}"),
                compile_lines.join("\n"),
            );
        }
    };
    if !compile_status.success() {
        return errored(
            bench,
            top,
            format!("Verilator compilation failed with status {compile_status}"),
            compile_lines.join("\n"),
        );
    }

    let exe_name = if cfg!(windows) {
        format!("V{run_top}.exe")
    } else {
        format!("V{run_top}")
    };
    let executable = build_dir.join(&exe_name);
    let mut run_cmd = std::process::Command::new(&executable);
    for (key, value) in toolchain.env() {
        run_cmd.env(key, value);
    }

    let started = Instant::now();
    let mut run_lines = Vec::new();
    let run_result = run_split(&mut run_cmd, cancelled, &mut |_, line| {
        run_lines.push(line.to_owned());
    });
    let wall_ms = started.elapsed().as_millis() as u64;
    let output = combine_output(&[], &run_lines);
    let waveform = wave_path
        .filter(|path| path.is_file())
        .map(Path::to_path_buf);

    classify_run(
        Simulator::Verilator,
        bench,
        top,
        run_result,
        wall_ms,
        output,
        waveform,
    )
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

fn is_harmless_icarus_line(line: &str) -> bool {
    line.contains(HARMLESS_ICARUS_MARKER)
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
    format!("{:x}", hash.finalize())
}

fn posix_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn sanitize_slug(text: &str) -> String {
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
