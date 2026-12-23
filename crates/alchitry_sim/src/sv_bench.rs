use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use alchitry_diagnostics::FileId;
use alchitry_toolchain::{Toolchain, process::ProcessError};
use sha2::{Digest, Sha256};
use sv_adapter::{SvOptions, SvSource, analyze};

use crate::{
    SimOptions, Simulator, StagedDesign, TestKind, TestReport, TestStatus, Trace,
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
            ..SvOptions::default()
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

    let hash = bench_hash(
        &staged.sources,
        &staged.includes,
        bench,
        &text,
        simulator,
        options.trace,
    );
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
                    escape_sv_string(&posix_path(wave))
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
                    escape_sv_string(&posix_path(wave))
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
        includes: &staged.includes,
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

    let name_map = staged.source_directory.join("name_map.json");
    let name_map = name_map.is_file().then_some(name_map);

    classify_run(
        run_output.simulator,
        bench,
        &top,
        run_output.run_result,
        run_output.wall_ms,
        output,
        waveform,
        name_map,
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

#[allow(clippy::too_many_arguments)]
fn classify_run(
    simulator: Simulator,
    bench: &Path,
    top: &str,
    run_result: Result<std::process::ExitStatus, ProcessError>,
    wall_ms: u64,
    output: String,
    waveform: Option<PathBuf>,
    name_map: Option<PathBuf>,
) -> TestReport {
    let make_report = |status, message, sim_time_ps| TestReport {
        file: bench.to_path_buf(),
        name: top.to_owned(),
        kind: TestKind::SystemVerilog,
        status,
        message,
        traceback: None,
        location: None,
        sim_time_ps,
        wall_ms,
        waveform: waveform.clone(),
        output: output.clone(),
        target_module: Some(top.to_owned()),
        ports: Vec::new(),
        name_map: name_map.clone(),
    };

    let status = match run_result {
        Ok(status) => status,
        Err(ProcessError::Cancelled) => {
            return make_report(
                TestStatus::Errored,
                Some("simulation cancelled".to_owned()),
                0,
            );
        }
        Err(error) => {
            return make_report(
                TestStatus::Errored,
                Some(format!("failed to run testbench executable: {error}")),
                0,
            );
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
        return make_report(TestStatus::Failed, Some(error_line), sim_time_ps);
    }

    if !status.success() {
        return make_report(
            TestStatus::Failed,
            Some(format!("testbench exited with status {status}")),
            sim_time_ps,
        );
    }

    if !reached_finish {
        return make_report(
            TestStatus::Failed,
            Some("testbench exited without calling $finish".to_owned()),
            sim_time_ps,
        );
    }

    make_report(TestStatus::Passed, None, sim_time_ps)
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

fn escape_sv_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

fn parse_sim_time_ps(simulator: Simulator, output: &str) -> u64 {
    match simulator {
        Simulator::Icarus => {
            // e.g. `...: $finish called at 10000 (1ps)` or `(10ns)` or `(100fs)`
            for line in output.lines() {
                if let Some((_, tail)) = line.split_once("$finish called at ") {
                    let digits: String = tail
                        .chars()
                        .take_while(|character| character.is_ascii_digit())
                        .collect();
                    if let Ok(value) = digits.parse::<u128>() {
                        let unit_str = tail
                            .split_once('(')
                            .and_then(|(_, rest)| rest.split_once(')'))
                            .map(|(inside, _)| inside.trim())
                            .unwrap_or("1ps");
                        let factor_digits: String = unit_str
                            .chars()
                            .take_while(|c| c.is_ascii_digit())
                            .collect();
                        let factor = factor_digits.parse::<u128>().unwrap_or(1).max(1);
                        let unit = unit_str[factor_digits.len()..].trim();
                        let scaled = value.saturating_mul(factor);
                        let ps = match unit {
                            "fs" => scaled / 1_000,
                            "ps" => scaled,
                            "ns" => scaled.saturating_mul(1_000),
                            "us" => scaled.saturating_mul(1_000_000),
                            "ms" => scaled.saturating_mul(1_000_000_000),
                            "s" => scaled.saturating_mul(1_000_000_000_000),
                            _ => scaled,
                        };
                        return u64::try_from(ps).unwrap_or(u64::MAX);
                    }
                }
            }
            0
        }
        Simulator::Verilator => {
            // e.g. `- Verilator: $finish at 10ns; walltime ...` or `12.5ns` or `1000fs`
            for line in output.lines() {
                if let Some((_, tail)) = line.split_once("Verilator: $finish at ") {
                    let token = tail.split(';').next().unwrap_or("").trim();
                    let num_str: String = token
                        .chars()
                        .take_while(|character| character.is_ascii_digit() || *character == '.')
                        .collect();
                    let unit = token[num_str.len()..].trim();
                    if let Ok(value) = num_str.parse::<f64>()
                        && value.is_finite()
                        && value >= 0.0
                    {
                        let ps = match unit {
                            "fs" => value / 1_000.0,
                            "ps" => value,
                            "ns" => value * 1_000.0,
                            "us" => value * 1_000_000.0,
                            "ms" => value * 1_000_000_000.0,
                            "s" => value * 1_000_000_000_000.0,
                            _ => value,
                        };
                        return if ps >= u64::MAX as f64 {
                            u64::MAX
                        } else {
                            ps.round() as u64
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
    includes: &[PathBuf],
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
    crate::hash_include_headers(&mut hash, includes);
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
        kind: TestKind::SystemVerilog,
        status: TestStatus::Errored,
        message: Some(message),
        traceback: None,
        location: None,
        sim_time_ps: 0,
        wall_ms: 0,
        waveform: None,
        output,
        target_module: Some(name.to_owned()),
        ports: Vec::new(),
        name_map: None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::Simulator;

    use super::{detect_sv_bench_top, find_failure_line, parse_sim_time_ps, verilator_safe_dir};

    #[test]
    fn parse_sim_time_ps_handles_icarus_and_verilator_units_and_missing() {
        assert_eq!(parse_sim_time_ps(Simulator::Icarus, "no finish here"), 0);
        assert_eq!(
            parse_sim_time_ps(Simulator::Icarus, "tb.sv:5: $finish called at 250 (1ps)"),
            250
        );
        assert_eq!(
            parse_sim_time_ps(Simulator::Icarus, "tb.sv:5: $finish called at 10 (1ns)"),
            10_000
        );
        assert_eq!(
            parse_sim_time_ps(Simulator::Icarus, "tb.sv:5: $finish called at 3 (1us)"),
            3_000_000
        );
        assert_eq!(
            parse_sim_time_ps(Simulator::Icarus, "tb.sv:5: $finish called at 2 (1ms)"),
            2_000_000_000
        );
        assert_eq!(
            parse_sim_time_ps(Simulator::Icarus, "tb.sv:5: $finish called at 1 (1s)"),
            1_000_000_000_000
        );

        assert_eq!(parse_sim_time_ps(Simulator::Verilator, "no finish here"), 0);
        assert_eq!(
            parse_sim_time_ps(
                Simulator::Verilator,
                "- Verilator: $finish at 42ps; walltime 0.001 s"
            ),
            42
        );
        assert_eq!(
            parse_sim_time_ps(
                Simulator::Verilator,
                "- Verilator: $finish at 10ns; walltime 0.001 s"
            ),
            10_000
        );
        assert_eq!(
            parse_sim_time_ps(
                Simulator::Verilator,
                "- Verilator: $finish at 5us; walltime 0.001 s"
            ),
            5_000_000
        );
        assert_eq!(
            parse_sim_time_ps(
                Simulator::Verilator,
                "- Verilator: $finish at 2ms; walltime 0.001 s"
            ),
            2_000_000_000
        );
        assert_eq!(
            parse_sim_time_ps(
                Simulator::Verilator,
                "- Verilator: $finish at 1s; walltime 0.001 s"
            ),
            1_000_000_000_000
        );
    }

    #[test]
    fn find_failure_line_detects_all_simulator_error_prefixes() {
        assert_eq!(find_failure_line("hello\n$finish called at 10 (1ns)"), None);
        assert_eq!(
            find_failure_line("info\n  ERROR: bad value\nmore"),
            Some("ERROR: bad value".to_owned())
        );
        assert_eq!(
            find_failure_line("FATAL: stopped"),
            Some("FATAL: stopped".to_owned())
        );
        assert_eq!(
            find_failure_line("%Error: tb.sv:4: failed"),
            Some("%Error: tb.sv:4: failed".to_owned())
        );
        assert_eq!(
            find_failure_line("%Fatal: tb.sv:4: abort"),
            Some("%Fatal: tb.sv:4: abort".to_owned())
        );
        assert_eq!(
            find_failure_line("tb.sv:5: Assertion failed in tb"),
            Some("tb.sv:5: Assertion failed in tb".to_owned())
        );
    }

    #[test]
    fn detect_sv_bench_top_prioritizes_filename_stem_and_handles_syntax_errors() {
        let multi = "module preferred_tb; endmodule\nmodule other_tb; endmodule\n";
        assert_eq!(
            detect_sv_bench_top(Path::new("preferred_tb.sv"), multi).as_deref(),
            Ok("preferred_tb")
        );
        assert_eq!(
            detect_sv_bench_top(Path::new("unrelated.sv"), multi).as_deref(),
            Ok("other_tb")
        );

        // Syntax error falls back to line scanner so compiler reports the real error.
        let broken = "module broken_tb;\n  assign = ???;\nendmodule\n";
        assert_eq!(
            detect_sv_bench_top(Path::new("broken_tb.sv"), broken).as_deref(),
            Ok("broken_tb")
        );

        let no_module = "// just comments\n";
        assert!(detect_sv_bench_top(Path::new("empty.sv"), no_module).is_err());
    }

    #[test]
    fn verilator_safe_dir_relocates_paths_with_spaces() {
        let hash = "0123456789abcdef0123456789abcdef";
        let clean = Path::new("/tmp/no_spaces/verilator");
        assert_eq!(verilator_safe_dir(clean, hash), clean);

        let spaced = Path::new("/tmp/path with spaces/verilator");
        let relocated = verilator_safe_dir(spaced, hash);
        assert!(!relocated.to_string_lossy().contains(' '));
        assert!(relocated.to_string_lossy().contains("0123456789abcdef"));
    }
}
