use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use alchitry_diagnostics::FileId;
use alchitry_toolchain::{Tool, Toolchain, process::ProcessError};
use sha2::{Digest, Sha256};
use sv_adapter::{SvOptions, SvSource, analyze};

use crate::{
    PortShape, SimOptions, Simulator, StagedDesign, TestKind, TestReport, TestStatus, Trace,
    sim_runner::{
        SimBackend, SimCompileConfig, SimCompileError, cached_compiled_sim, compile_sim,
        posix_path, run_compiled_sim, sanitize_slug,
    },
    simulator::{require, resolve_simulator},
};

pub fn detect_sv_bench_top(bench: &Path, text: &str) -> Result<String, String> {
    detect_sv_bench_top_with_headers(bench, text, &[])
}

pub fn detect_sv_bench_top_with_headers(
    bench: &Path,
    text: &str,
    headers: &[SvSource],
) -> Result<String, String> {
    let source = SvSource {
        file: FileId(0),
        path: bench.to_path_buf(),
        text: text.to_owned(),
    };
    let analysis = analyze(
        &[source],
        headers,
        &SvOptions {
            lint: false,
            ..SvOptions::default()
        },
    );
    let portless: Vec<String> = analysis
        .modules
        .iter()
        .filter(|module| module.file == FileId(0) && module.ports.is_empty())
        .map(|module| module.name.clone())
        .collect();
    if let Some(stem) = bench.file_stem().and_then(|stem| stem.to_str())
        && let Some(exact) = portless.iter().find(|name| name.as_str() == stem)
    {
        return Ok(exact.clone());
    }
    if portless.len() > 1 {
        let instantiated: HashSet<String> = sv_adapter::extract_module_summaries(bench, text)
            .into_iter()
            .flat_map(|m| m.instances.into_iter().map(|i| i.module_name))
            .collect();
        if let Some(root) = portless.iter().find(|name| !instantiated.contains(*name)) {
            return Ok(root.clone());
        }
    }
    if let Some(first) = portless.first() {
        return Ok(first.clone());
    }
    if analysis
        .modules
        .iter()
        .any(|module| module.file == FileId(0))
    {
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

/// Infers the primary project DUT module instantiated inside an SV testbench's top module.
pub fn infer_sv_bench_dut(
    bench: &Path,
    text: &str,
    top: &str,
    known_modules: &HashSet<String>,
) -> Option<String> {
    infer_sv_bench_dut_instance(bench, text, top, known_modules).map(|(module, _)| module)
}

/// Infers `(module_name, instance_name)` for the primary project DUT instantiated inside an
/// SV testbench's top module.
pub(crate) fn infer_sv_bench_dut_instance(
    bench: &Path,
    text: &str,
    top: &str,
    known_modules: &HashSet<String>,
) -> Option<(String, String)> {
    if known_modules.is_empty() {
        return None;
    }
    let summaries = sv_adapter::extract_module_summaries(bench, text);
    let summary = summaries
        .iter()
        .find(|m| m.name == top)
        .or_else(|| summaries.first())?;
    let matching: Vec<&sv_adapter::SvInstanceSummary> = summary
        .instances
        .iter()
        .filter(|inst| known_modules.contains(&inst.module_name))
        .collect();
    if matching.is_empty() {
        return None;
    }
    // Prefer conventionally named DUT instances (`dut`, `uut`, `u_dut`, `u_uut`).
    if let Some(preferred) = matching.iter().find(|inst| {
        let lower = inst.instance_name.to_ascii_lowercase();
        matches!(lower.as_str(), "dut" | "uut" | "u_dut" | "u_uut")
    }) {
        return Some((
            preferred.module_name.clone(),
            preferred.instance_name.clone(),
        ));
    }
    Some((
        matching[0].module_name.clone(),
        matching[0].instance_name.clone(),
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
        let mut rest = rest.trim_start();
        for lifetime in ["automatic", "static"] {
            if let Some(after) = rest.strip_prefix(lifetime)
                && after.starts_with(char::is_whitespace)
            {
                rest = after.trim_start();
                break;
            }
        }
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

pub(crate) fn collect_staged_headers(includes: &[PathBuf]) -> Vec<SvSource> {
    let mut headers = Vec::new();
    let mut next_id = 1u32;
    let mut stack: Vec<PathBuf> = includes.to_vec();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                stack.push(path);
                continue;
            }
            let is_header = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "svh" | "vh"));
            if is_header && let Ok(text) = fs::read_to_string(&path) {
                headers.push(SvSource {
                    file: FileId(next_id),
                    path,
                    text,
                });
                next_id = next_id.saturating_add(1);
            }
        }
    }
    headers
}

fn verilator_wrapper_source(
    top: &str,
    extra_toplevels: &[String],
    wave_path: Option<&Path>,
) -> String {
    use alchitry_waveform::{SV_DUMP_WRAPPER_INSTANCE, SV_DUMP_WRAPPER_MODULE};

    let mut content =
        format!("module {SV_DUMP_WRAPPER_MODULE};\n    {top} {SV_DUMP_WRAPPER_INSTANCE}();\n");
    for extra in extra_toplevels {
        content.push_str(&format!("    {extra} {extra}();\n"));
    }
    if let Some(wave) = wave_path {
        content.push_str(&format!(
            "    initial begin\n        $dumpfile(\"{}\");\n        $dumpvars(0, {SV_DUMP_WRAPPER_INSTANCE});\n    end\n",
            escape_sv_string(&posix_path(wave))
        ));
    }
    content.push_str("endmodule\n");
    content
}

pub fn run_sv_bench(
    staged: &StagedDesign,
    bench: &Path,
    toolchain: &Toolchain,
    options: &SimOptions,
) -> TestReport {
    let cancelled = AtomicBool::new(false);
    run_sv_bench_with_ports_and_cancel(staged, bench, toolchain, options, Vec::new(), &cancelled)
}

pub fn run_sv_bench_with_cancel(
    staged: &StagedDesign,
    bench: &Path,
    toolchain: &Toolchain,
    options: &SimOptions,
    cancelled: &AtomicBool,
) -> TestReport {
    run_sv_bench_with_ports_and_cancel(staged, bench, toolchain, options, Vec::new(), cancelled)
}

pub fn run_sv_bench_with_ports_and_cancel(
    staged: &StagedDesign,
    bench: &Path,
    toolchain: &Toolchain,
    options: &SimOptions,
    dut_ports: Vec<PortShape>,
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

    let staged_headers = collect_staged_headers(&staged.includes);
    let top = match detect_sv_bench_top_with_headers(bench, &text, &staged_headers) {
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

    let bench_has_dump = sv_adapter::has_dump_calls_with_config(
        bench,
        &text,
        &staged_headers,
        &staged.defines,
        &staged.includes,
    );
    let custom_dump_raw = bench_has_dump
        .then(|| {
            sv_adapter::extract_dumpfile_path_with_config(
                bench,
                &text,
                &staged_headers,
                &staged.defines,
                &staged.includes,
            )
        })
        .flatten();
    let (effective_verilator_trace, effective_icarus_fst) =
        effective_dump_trace(options.trace, bench_has_dump, custom_dump_raw.as_deref());
    let verilator_assert = true;
    let verilator_optimize = false;
    let tool_fingerprint = simulator_tool_fingerprint(simulator, toolchain);
    let hash = bench_hash(
        &staged.sources,
        &staged.includes,
        &staged.defines,
        &staged.extra_toplevels,
        bench,
        &text,
        simulator,
        effective_verilator_trace,
        effective_icarus_fst,
        verilator_assert,
        verilator_optimize,
        bench_has_dump,
        &tool_fingerprint,
        &options.out_dir,
    );
    let slug = sanitize_slug(&format!("{top}_{}", &hash[..12]));
    let injected_wave_path = if bench_has_dump {
        None
    } else {
        match options.trace {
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
        }
    };
    if let Some(wave) = &injected_wave_path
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

    let (build_dir, run_top, all_sources, backend) = match simulator {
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
            if let Some(wave) = &injected_wave_path {
                let dump_mod = alchitry_waveform::SV_DUMP_WRAPPER_MODULE;
                let dump_sv = build_dir.join(format!("{dump_mod}.sv"));
                let content = format!(
                    "module {dump_mod};\n    initial begin\n        $dumpfile(\"{}\");\n        $dumpvars(0, {top});\n    end\nendmodule\n",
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
                extra_toplevels.push(dump_mod.to_owned());
                all_sources.push(dump_sv);
            }
            extra_toplevels.extend(staged.extra_toplevels.iter().cloned());

            let backend = SimBackend::Icarus {
                extra_toplevels,
                vvp_output: build_dir.join(format!("{top}.vvp")),
                vvp_fst: effective_icarus_fst,
                filter_harmless: true,
            };
            (build_dir, top.clone(), all_sources, backend)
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
            let needs_wrapper = injected_wave_path.is_some() || !staged.extra_toplevels.is_empty();
            let run_top = if needs_wrapper {
                let dump_mod = alchitry_waveform::SV_DUMP_WRAPPER_MODULE;
                let dump_sv = build_dir.join(format!("{dump_mod}.sv"));
                let content = verilator_wrapper_source(
                    &top,
                    &staged.extra_toplevels,
                    injected_wave_path.as_deref(),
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
                dump_mod.to_owned()
            } else {
                top.clone()
            };

            let backend = SimBackend::Verilator {
                build_dir: build_dir.clone(),
                trace: effective_verilator_trace,
                jobs: options.jobs,
                assert: verilator_assert,
                optimize: verilator_optimize,
            };
            (build_dir, run_top, all_sources, backend)
        }
    };

    // Map space-free Verilator `_src/NNN_clean` copies back to original source paths so
    // parsed failure locations point directly at the user's source/testbench file.
    let source_path_map = build_source_path_map(&all_sources, bench);

    // Reuse cached compiled artifact when the SHA-256 build stamp matches.
    let stamp_path = build_dir.join(".built");
    let cached = cached_compiled_sim(&run_top, &backend);
    let cache_hit = is_build_cache_hit(&stamp_path, &cached.artifact, &hash);

    let compiled = if cache_hit {
        cached
    } else {
        let config = SimCompileConfig {
            toolchain,
            top_module: &run_top,
            sources: &all_sources,
            includes: &staged.includes,
            defines: &staged.defines,
            backend,
        };
        match compile_sim(&config, cancelled) {
            Ok(compiled) => {
                if compiled.artifact.is_file() {
                    let _ = fs::write(&stamp_path, &hash);
                }
                compiled
            }
            Err(error) => {
                return compile_error_report(bench, &top, error, dut_ports, &source_path_map);
            }
        }
    };

    // Remove any stale waveform (injected or user `$dumpfile`) from a prior cached run before executing.
    let custom_dump_path = custom_dump_raw
        .as_deref()
        .map(|raw| resolve_custom_dump_target(raw, &build_dir));
    if let Some(wave) = &injected_wave_path
        && wave.is_file()
    {
        let _ = fs::remove_file(wave);
    }
    if let Some(wave) = &custom_dump_path
        && wave.is_file()
    {
        let _ = fs::remove_file(wave);
    }

    let run_output = run_compiled_sim(&compiled, toolchain, cancelled);

    let output = match run_output.simulator {
        Simulator::Icarus => combine_output(&run_output.compile_lines, &run_output.run_lines),
        Simulator::Verilator => combine_output(&[], &run_output.run_lines),
    };
    let waveform = injected_wave_path
        .as_deref()
        .filter(|path| path.is_file())
        .map(Path::to_path_buf)
        .or_else(|| custom_dump_path.filter(|path| path.is_file()));

    let name_map = staged.source_directory.join("name_map.json");
    let name_map = name_map.is_file().then_some(name_map);

    let allows_silent_finish = sv_adapter::has_silent_finish(&text);
    classify_run(
        run_output.simulator,
        bench,
        &top,
        run_output.run_result,
        run_output.wall_ms,
        output,
        waveform,
        name_map,
        dut_ports,
        allows_silent_finish,
        &source_path_map,
    )
}

fn is_build_cache_hit(stamp_path: &Path, artifact: &Path, expected_hash: &str) -> bool {
    artifact.is_file()
        && stamp_path.is_file()
        && fs::read_to_string(stamp_path).ok().as_deref() == Some(expected_hash)
}

fn resolve_custom_dump_target(raw: &str, build_dir: &Path) -> PathBuf {
    let direct = PathBuf::from(raw);
    if direct.is_absolute() {
        direct
    } else {
        build_dir.join(direct)
    }
}

fn build_source_path_map(all_sources: &[PathBuf], bench: &Path) -> HashMap<String, PathBuf> {
    let mut map = HashMap::new();
    if let Some(name) = bench.file_name().and_then(|n| n.to_str()) {
        map.insert(name.to_owned(), bench.to_path_buf());
    }
    for (index, src) in all_sources.iter().enumerate() {
        if let Some(name) = src.file_name().and_then(|n| n.to_str()) {
            let clean: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            map.insert(format!("{index:03}_{clean}"), src.clone());
            map.entry(name.to_owned()).or_insert_with(|| src.clone());
        }
    }
    map
}

fn compile_error_report(
    bench: &Path,
    top: &str,
    error: SimCompileError,
    dut_ports: Vec<PortShape>,
    source_path_map: &HashMap<String, PathBuf>,
) -> TestReport {
    let mut report = match error {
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
            let output = output_lines.join("\n");
            let message = find_failure_line(&output)
                .unwrap_or_else(|| format!("{label} compilation failed with status {status}"));
            let (location, traceback) =
                parse_failure_location_and_traceback(&output, bench, source_path_map);
            let mut r = errored(bench, top, message, output);
            r.location = location;
            r.traceback = traceback;
            r
        }
    };
    report.ports = dut_ports;
    report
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
    dut_ports: Vec<PortShape>,
    allows_silent_finish: bool,
    source_path_map: &HashMap<String, PathBuf>,
) -> TestReport {
    let make_report = |status, message, sim_time_ps, location, traceback| TestReport {
        file: bench.to_path_buf(),
        name: top.to_owned(),
        kind: TestKind::SystemVerilog,
        status,
        message,
        traceback,
        location,
        sim_time_ps,
        wall_ms,
        waveform: waveform.clone(),
        output: output.clone(),
        target_module: Some(top.to_owned()),
        ports: dut_ports.clone(),
        name_map: name_map.clone(),
    };

    let status = match run_result {
        Ok(status) => status,
        Err(ProcessError::Cancelled) => {
            return make_report(
                TestStatus::Errored,
                Some("simulation cancelled".to_owned()),
                0,
                None,
                None,
            );
        }
        Err(error) => {
            return make_report(
                TestStatus::Errored,
                Some(format!("failed to run testbench executable: {error}")),
                0,
                None,
                None,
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
        let (location, traceback) =
            parse_failure_location_and_traceback(&output, bench, source_path_map);
        return make_report(
            TestStatus::Failed,
            Some(error_line),
            sim_time_ps,
            location,
            traceback,
        );
    }

    if !status.success() {
        let (location, traceback) =
            parse_failure_location_and_traceback(&output, bench, source_path_map);
        return make_report(
            TestStatus::Failed,
            Some(format!("testbench exited with status {status}")),
            sim_time_ps,
            location,
            traceback,
        );
    }

    if !reached_finish && !allows_silent_finish {
        return make_report(
            TestStatus::Failed,
            Some("testbench exited without calling $finish".to_owned()),
            sim_time_ps,
            None,
            None,
        );
    }

    make_report(TestStatus::Passed, None, sim_time_ps, None, None)
}

fn find_failure_line(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if is_failure_diagnostic_line(trimmed) {
            return Some(trimmed.to_owned());
        }
    }
    None
}

fn is_failure_diagnostic_line(trimmed: &str) -> bool {
    let after_ts = if trimmed.starts_with('[')
        && let Some((_, rest)) = trimmed.split_once(']')
    {
        rest.trim_start()
    } else {
        trimmed
    };
    after_ts.starts_with("ERROR:")
        || after_ts.starts_with("FATAL:")
        || after_ts.starts_with("%Error")
        || after_ts.starts_with("%Fatal")
        || is_simulator_assertion_line(after_ts)
        || trimmed.contains(": error:")
        || trimmed.contains(": syntax error")
}

fn is_simulator_assertion_line(line: &str) -> bool {
    if line.starts_with("Assertion failed") || line.starts_with("ASSERTION FAILED") {
        return true;
    }
    if let Some((prefix, _)) = line.split_once(": Assertion failed")
        && let Some((_, line_num)) = prefix.rsplit_once(':')
        && !line_num.is_empty()
        && line_num.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    false
}

/// Parses Icarus and Verilator error / assertion output into `(location, traceback)` so the
/// GUI failure banner can jump straight to the failing line in the source or testbench file.
pub(crate) fn parse_failure_location_and_traceback(
    output: &str,
    bench: &Path,
    source_path_map: &HashMap<String, PathBuf>,
) -> (Option<(PathBuf, u32)>, Option<String>) {
    let lines: Vec<&str> = output.lines().collect();
    if lines.is_empty() {
        return (None, None);
    }

    let mut first_failure_idx = None;
    let mut location = None;

    for (idx, &line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if is_failure_diagnostic_line(trimmed) {
            if first_failure_idx.is_none() {
                first_failure_idx = Some(idx);
            }
            if location.is_none() {
                location = extract_sv_line_location(trimmed, bench, source_path_map);
            }
        }
    }
    if location.is_none() {
        for &line in &lines {
            if let Some(loc) = extract_sv_line_location(line.trim(), bench, source_path_map) {
                location = Some(loc);
                break;
            }
        }
    }

    let traceback = if let Some(start) = first_failure_idx {
        let end = (start + 8).min(lines.len());
        let excerpt: Vec<&str> = lines[start..end]
            .iter()
            .copied()
            .filter(|l| !l.trim().is_empty())
            .collect();
        (!excerpt.is_empty()).then(|| excerpt.join("\n"))
    } else {
        let non_empty: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|l| !l.trim().is_empty())
            .take(8)
            .collect();
        (!non_empty.is_empty()).then(|| non_empty.join("\n"))
    };

    (location, traceback)
}

fn extract_sv_line_location(
    line: &str,
    bench: &Path,
    source_path_map: &HashMap<String, PathBuf>,
) -> Option<(PathBuf, u32)> {
    // Strip optional Verilator `[timestamp]` prefix and `%Error[-CODE]:` / `%Fatal:` / `ERROR:` / `FATAL:` labels.
    let mut rest = line.trim();
    if rest.starts_with('[')
        && let Some((_, after)) = rest.split_once(']')
    {
        rest = after.trim_start();
    }
    for prefix in ["%Error", "%Fatal", "ERROR:", "FATAL:"] {
        if let Some(after) = rest.strip_prefix(prefix) {
            if let Some((_, tail)) = after.split_once(':')
                && (prefix == "%Error" || prefix == "%Fatal")
            {
                rest = tail.trim_start();
            } else {
                rest = after.trim_start();
            }
            break;
        }
    }

    // Look for `<path>:<line>:` (preserving Windows drive prefixes like `C:\...` or `C:/...`).
    let bytes = rest.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx] == b':' {
            // Skip Windows drive letter colon (`C:\` or `C:/`).
            if idx == 1
                && bytes[0].is_ascii_alphabetic()
                && bytes.get(2).is_some_and(|&b| b == b'\\' || b == b'/')
            {
                idx += 1;
                continue;
            }
            let path_part = rest[..idx].trim().trim_matches('"');
            let after_colon = &rest[idx + 1..];
            let digits: String = after_colon
                .chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect();
            let after_digits = &after_colon[digits.len()..];
            if !path_part.is_empty()
                && !digits.is_empty()
                && (after_digits.is_empty()
                    || after_digits.starts_with(':')
                    || after_digits.starts_with(' '))
                && looks_like_hdl_path(path_part)
                && let Ok(line_num) = digits.parse::<u32>()
                && line_num > 0
            {
                let resolved = resolve_reported_path(path_part, bench, source_path_map);
                return Some((resolved, line_num));
            }
        }
        idx += 1;
    }
    None
}

fn looks_like_hdl_path(path_str: &str) -> bool {
    let lower = path_str.to_ascii_lowercase();
    lower.ends_with(".sv")
        || lower.ends_with(".v")
        || lower.ends_with(".svh")
        || lower.ends_with(".vh")
        || lower.ends_with(".luc")
}

fn resolve_reported_path(
    raw: &str,
    bench: &Path,
    source_path_map: &HashMap<String, PathBuf>,
) -> PathBuf {
    let try_resolve = |candidate: &str| -> Option<PathBuf> {
        let normalized = candidate.replace('\\', "/");
        // Always remap Verilator's staged space-free `_src/NNN_clean` copies back to user sources.
        if (normalized.contains("/_src/") || normalized.starts_with("_src/"))
            && let Some(file_name) = normalized.rsplit('/').next()
            && let Some(mapped) = source_path_map.get(file_name)
        {
            return Some(mapped.clone());
        }
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return Some(path);
        }
        if let Some(file_name) = normalized.rsplit('/').next()
            && let Some(mapped) = source_path_map.get(file_name)
        {
            return Some(mapped.clone());
        }
        if bench.file_name().and_then(|n| n.to_str()) == normalized.rsplit('/').next() {
            return Some(bench.to_path_buf());
        }
        None
    };

    if let Some(found) = try_resolve(raw) {
        return found;
    }
    if let Some(last_token) = raw.split_whitespace().last()
        && last_token != raw
        && looks_like_hdl_path(last_token)
        && let Some(found) = try_resolve(last_token)
    {
        return found;
    }
    PathBuf::from(raw)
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

fn effective_dump_trace(
    requested: Trace,
    bench_has_dump: bool,
    custom_dump_raw: Option<&str>,
) -> (Trace, bool) {
    let custom_lower = custom_dump_raw.map(str::to_ascii_lowercase);
    let custom_is_vcd = custom_lower
        .as_deref()
        .is_some_and(|raw| raw.ends_with(".vcd"));
    let custom_is_fst = custom_lower
        .as_deref()
        .is_some_and(|raw| raw.ends_with(".fst"));

    let verilator_trace = if bench_has_dump {
        if custom_is_fst {
            Trace::Fst
        } else if custom_is_vcd {
            Trace::Vcd
        } else if requested == Trace::None {
            // Verilator ignores `$dumpfile`/`$dumpvars` unless built with `--trace`/`--trace-fst`.
            Trace::Vcd
        } else {
            requested
        }
    } else {
        requested
    };

    let icarus_fst = if bench_has_dump {
        if custom_is_fst {
            true
        } else if custom_is_vcd {
            false
        } else {
            requested == Trace::Fst
        }
    } else {
        requested == Trace::Fst
    };

    (verilator_trace, icarus_fst)
}

fn simulator_tool_fingerprint(simulator: Simulator, toolchain: &Toolchain) -> String {
    let tool = match simulator {
        Simulator::Icarus => Tool::Iverilog,
        Simulator::Verilator => Tool::Verilator,
    };
    let path = toolchain.path(tool);
    let meta_sig = fs::metadata(&path)
        .map(|meta| {
            let len = meta.len();
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{len}:{mtime}")
        })
        .unwrap_or_default();
    format!("{}|{meta_sig}", posix_path(&path))
}

#[allow(clippy::too_many_arguments)]
fn bench_hash(
    sources: &[PathBuf],
    includes: &[PathBuf],
    defines: &[(String, String)],
    extra_toplevels: &[String],
    bench: &Path,
    bench_text: &str,
    simulator: Simulator,
    verilator_trace: Trace,
    icarus_fst: bool,
    verilator_assert: bool,
    verilator_optimize: bool,
    bench_has_dump: bool,
    tool_fingerprint: &str,
    out_dir: &Path,
) -> String {
    let mut hash = Sha256::new();
    hash.update(b"sv_bench_v4\0");
    hash.update(tool_fingerprint.as_bytes());
    hash.update([0]);
    for source in sources {
        hash.update(source.to_string_lossy().as_bytes());
        hash.update([0]);
        if let Ok(bytes) = fs::read(source) {
            hash.update(bytes);
        }
        hash.update([0]);
    }
    crate::hash_include_headers(&mut hash, includes);
    for (k, v) in defines {
        hash.update(k.as_bytes());
        hash.update(b"=");
        hash.update(v.as_bytes());
        hash.update([0]);
    }
    for extra in extra_toplevels {
        hash.update(extra.as_bytes());
        hash.update([0]);
    }
    hash.update(bench.to_string_lossy().as_bytes());
    hash.update([0]);
    hash.update(bench_text.as_bytes());
    hash.update([
        simulator as u8,
        verilator_trace as u8,
        u8::from(icarus_fst),
        u8::from(verilator_assert),
        u8::from(verilator_optimize),
        u8::from(bench_has_dump),
    ]);
    if simulator == Simulator::Verilator {
        for flag in crate::sim_runner::VERILATOR_WARN_FLAGS {
            hash.update(flag.as_bytes());
            hash.update([0]);
        }
    }
    if !bench_has_dump && verilator_trace != Trace::None {
        // Injected `alchitry_sv_dump.sv` embeds `out_dir` in `$dumpfile(...)`.
        hash.update(posix_path(out_dir).as_bytes());
    }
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

    use crate::{Simulator, Trace};

    use super::{
        detect_sv_bench_top, effective_dump_trace, find_failure_line, parse_sim_time_ps,
        verilator_safe_dir,
    };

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
        // Arbitrary `$display` messages mentioning "Assertion failed" must not trigger failures.
        assert_eq!(
            find_failure_line("INFO: Assertion failed count = 0\n$finish called at 10 (1ns)"),
            None
        );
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
            find_failure_line("[10] %Error: tb.sv:4: Assertion failed in tb"),
            Some("[10] %Error: tb.sv:4: Assertion failed in tb".to_owned())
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
    fn effective_dump_trace_handles_verilator_none_and_custom_fst_vcd_extensions() {
        // Verilator with Trace::None + user $dumpfile must enable tracing.
        assert_eq!(
            effective_dump_trace(Trace::None, true, Some("custom.vcd")),
            (Trace::Vcd, false)
        );
        assert_eq!(
            effective_dump_trace(Trace::None, true, Some("custom.fst")),
            (Trace::Fst, true)
        );
        assert_eq!(
            effective_dump_trace(Trace::None, true, None),
            (Trace::Vcd, false)
        );
        // Custom `.fst` with requested `Trace::Vcd` must switch both simulators to FST.
        assert_eq!(
            effective_dump_trace(Trace::Vcd, true, Some("wave.fst")),
            (Trace::Fst, true)
        );
        // Custom `.vcd` with requested `Trace::Fst` must switch both simulators to VCD.
        assert_eq!(
            effective_dump_trace(Trace::Fst, true, Some("wave.vcd")),
            (Trace::Vcd, false)
        );
        // Without user dump calls, follow requested trace.
        assert_eq!(
            effective_dump_trace(Trace::None, false, None),
            (Trace::None, false)
        );
        assert_eq!(
            effective_dump_trace(Trace::Fst, false, None),
            (Trace::Fst, true)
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
            Ok("preferred_tb")
        );
        let with_helper =
            "module clk_helper; endmodule\nmodule real_tb; clk_helper u0(); endmodule\n";
        assert_eq!(
            detect_sv_bench_top(Path::new("unrelated.sv"), with_helper).as_deref(),
            Ok("real_tb")
        );

        // Syntax error falls back to line scanner so compiler reports the real error.
        let broken = "module broken_tb;\n  assign = ???;\nendmodule\n";
        assert_eq!(
            detect_sv_bench_top(Path::new("broken_tb.sv"), broken).as_deref(),
            Ok("broken_tb")
        );

        let auto_broken = "module automatic auto_tb;\n  assign = ???;\nendmodule\n";
        assert_eq!(
            detect_sv_bench_top(Path::new("auto_tb.sv"), auto_broken).as_deref(),
            Ok("auto_tb")
        );

        let header = sv_adapter::SvSource {
            file: alchitry_diagnostics::FileId(1),
            path: std::path::PathBuf::from("inc/macros.svh"),
            text: "`define TB_NAME hdr_tb\n".to_owned(),
        };
        let with_header = "`include \"macros.svh\"\nmodule `TB_NAME; initial $finish; endmodule\n";
        assert_eq!(
            super::detect_sv_bench_top_with_headers(
                Path::new("inc/hdr_tb.sv"),
                with_header,
                &[header]
            )
            .as_deref(),
            Ok("hdr_tb")
        );

        let no_module = "// just comments\n";
        assert!(detect_sv_bench_top(Path::new("empty.sv"), no_module).is_err());
    }

    #[test]
    fn silent_finish_zero_is_detected_and_allowed_without_banner() {
        assert!(sv_adapter::has_silent_finish(
            "module tb; initial begin #1; $finish(0); end endmodule"
        ));
        assert!(sv_adapter::has_silent_finish(
            "module tb; initial begin $finish((0)); end endmodule"
        ));
        assert!(sv_adapter::has_silent_finish(
            "module tb; initial begin $finish(((32'd0))); end endmodule"
        ));
        assert!(sv_adapter::has_silent_finish(
            "module tb; initial begin $finish(32'd0); end endmodule"
        ));
        assert!(sv_adapter::has_silent_finish(
            "module tb; initial begin $finish('0); end endmodule"
        ));
        assert!(!sv_adapter::has_silent_finish(
            "module tb; initial begin // $finish(0);\n $finish(1); end endmodule"
        ));
        assert!(!sv_adapter::has_silent_finish(
            "module tb; initial begin $display(\"$finish(0)\"); end endmodule"
        ));

        #[cfg(unix)]
        {
            use std::collections::HashMap;
            use std::os::unix::process::ExitStatusExt as _;
            let ok_status = std::process::ExitStatus::from_raw(0);
            let empty_map = HashMap::new();
            let passed = super::classify_run(
                Simulator::Icarus,
                Path::new("tb.sv"),
                "tb",
                Ok(ok_status),
                1,
                String::new(),
                None,
                None,
                Vec::new(),
                true,
                &empty_map,
            );
            assert_eq!(passed.status, crate::TestStatus::Passed);

            let failed = super::classify_run(
                Simulator::Icarus,
                Path::new("tb.sv"),
                "tb",
                Ok(ok_status),
                1,
                String::new(),
                None,
                None,
                Vec::new(),
                false,
                &empty_map,
            );
            assert_eq!(failed.status, crate::TestStatus::Failed);
            assert!(failed.message.as_deref().unwrap_or("").contains("$finish"));
        }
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

    #[test]
    fn verilator_wrapper_instantiates_extra_toplevels_with_and_without_wave() {
        let with_wave = super::verilator_wrapper_source(
            "my_tb",
            &["glbl".to_owned()],
            Some(Path::new("/tmp/out.fst")),
        );
        assert!(with_wave.contains("my_tb tb();"), "{with_wave}");
        assert!(with_wave.contains("glbl glbl();"), "{with_wave}");
        assert!(
            with_wave.contains("$dumpfile(\"/tmp/out.fst\")"),
            "{with_wave}"
        );
        assert!(with_wave.contains("$dumpvars(0, tb);"), "{with_wave}");

        let no_wave = super::verilator_wrapper_source("my_tb", &["glbl".to_owned()], None);
        assert!(no_wave.contains("my_tb tb();"), "{no_wave}");
        assert!(no_wave.contains("glbl glbl();"), "{no_wave}");
        assert!(!no_wave.contains("$dumpfile"), "{no_wave}");
    }

    #[test]
    fn parses_icarus_verilator_and_windows_failure_locations_and_remaps_staged_copies() {
        use std::path::PathBuf;

        let bench = PathBuf::from("/proj/tests/counter_tb.sv");
        let source_map = super::build_source_path_map(
            &[PathBuf::from("/proj/source/counter.sv"), bench.clone()],
            &bench,
        );

        let verilator_assert = "\
[15000] %Error: /tmp/build/_src/001_counter_tb.sv:42: Assertion failed in alchitry_sv_dump.tb: expected 5
%Error: /tmp/build/_src/001_counter_tb.sv:42: Verilog $stop
";
        let (loc, tb) =
            super::parse_failure_location_and_traceback(verilator_assert, &bench, &source_map);
        assert_eq!(loc, Some((bench.clone(), 42)));
        assert!(tb.as_deref().unwrap_or("").contains("Assertion failed"));

        let icarus_err = "/proj/tests/counter_tb.sv:19: error: Unable to bind wire `missing`\n";
        let (loc, tb) =
            super::parse_failure_location_and_traceback(icarus_err, &bench, &source_map);
        assert_eq!(loc, Some((bench.clone(), 19)));
        assert!(tb.as_deref().unwrap_or("").contains("Unable to bind"));

        let win_err = "%Error-SYNTAX: C:\\Users\\dev\\tests\\my_tb.sv:14:5: syntax error\n";
        let win_bench = PathBuf::from("C:\\Users\\dev\\tests\\my_tb.sv");
        let win_map = std::collections::HashMap::new();
        let (loc, _) = super::parse_failure_location_and_traceback(win_err, &win_bench, &win_map);
        assert_eq!(loc, Some((win_bench, 14)));
    }

    #[test]
    fn infers_primary_dut_module_preferring_standard_dut_instance_names() {
        use std::collections::HashSet;

        let tb_src = r#"
module my_tb;
    helper_mod u_help();
    counter dut (.clk(clk));
endmodule
"#;
        let known: HashSet<String> = ["helper_mod".to_owned(), "counter".to_owned()].into();
        assert_eq!(
            super::infer_sv_bench_dut(Path::new("my_tb.sv"), tb_src, "my_tb", &known).as_deref(),
            Some("counter")
        );

        let fallback_tb = "module my_tb; unknown_stub u0(); counter u_cnt(); endmodule\n";
        assert_eq!(
            super::infer_sv_bench_dut(Path::new("my_tb.sv"), fallback_tb, "my_tb", &known)
                .as_deref(),
            Some("counter")
        );
    }

    #[test]
    fn parameterized_dut_port_shapes_apply_sv_bench_overrides() {
        use alchitry_project::{FileRole, Workspace};

        let mut ws = Workspace::new();
        ws.upsert_file(
            "source/counter.sv",
            "module counter #(parameter int W = 8) (input logic clk, output logic [W-1:0] count);\n    assign count = '0;\nendmodule\n",
            FileRole::Source,
        )
        .unwrap();
        let tb_src = r#"
module counter_tb;
    localparam int TEST_W = 16;
    logic clk;
    logic [TEST_W-1:0] count;
    counter #(.W(TEST_W)) dut (.clk(clk), .count(count));
    initial $finish;
endmodule
"#;
        let dir = std::env::temp_dir().join(format!(
            "alchitry-sv-bench-param-dut-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let staged = crate::stage(&mut ws, dir.join("staged")).expect("stage");

        let overrides = sv_adapter::extract_sv_instance_param_overrides(
            Path::new("counter_tb.sv"),
            tb_src,
            &[],
            &[],
            &[],
            "counter_tb",
            "dut",
        );
        assert_eq!(
            overrides,
            vec![sv_adapter::SvParamOverride::Named("W".to_owned(), 16)]
        );
        let ports =
            crate::manifest::port_shapes_for_module(&mut ws, &staged, "counter", &overrides);
        let count_port = ports
            .iter()
            .find(|p| p.lucid_name == "count")
            .expect("count port");
        assert_eq!(count_port.bits, 16, "overridden W=16 must decode as 16-bit");

        // Positional override `#(24)` should also resolve to `W = 24`.
        let pos_tb = "module counter_tb; logic clk; logic [23:0] count; counter #(24) dut (.clk(clk), .count(count)); endmodule\n";
        let pos_overrides = sv_adapter::extract_sv_instance_param_overrides(
            Path::new("counter_tb.sv"),
            pos_tb,
            &[],
            &[],
            &[],
            "counter_tb",
            "dut",
        );
        let pos_ports =
            crate::manifest::port_shapes_for_module(&mut ws, &staged, "counter", &pos_overrides);
        let pos_count = pos_ports
            .iter()
            .find(|p| p.lucid_name == "count")
            .expect("count port");
        assert_eq!(
            pos_count.bits, 24,
            "positional override #(24) must decode as 24-bit"
        );

        // Positional overrides with an earlier un-evaluable type parameter or unknown symbol
        // must preserve slot index (slot 1 -> W, never shifting onto slot 0).
        let mut ws_typed = Workspace::new();
        ws_typed
            .upsert_file(
                "source/typed_dut.sv",
                "module typed_dut #(parameter type T = logic, parameter int W = 8) (input logic clk, output logic [W-1:0] data);\n    assign data = '0;\nendmodule\n",
                FileRole::Source,
            )
            .unwrap();
        let staged_typed = crate::stage(&mut ws_typed, dir.join("staged_typed")).expect("stage");
        let typed_tb = "module tb; logic clk; logic [19:0] data; typed_dut #(logic [3:0], 20) dut (.clk(clk), .data(data)); endmodule\n";
        let typed_overrides = sv_adapter::extract_sv_instance_param_overrides(
            Path::new("tb.sv"),
            typed_tb,
            &[],
            &[],
            &[],
            "tb",
            "dut",
        );
        assert_eq!(
            typed_overrides,
            vec![sv_adapter::SvParamOverride::Positional(1, 20)]
        );
        let typed_ports = crate::manifest::port_shapes_for_module(
            &mut ws_typed,
            &staged_typed,
            "typed_dut",
            &typed_overrides,
        );
        let data_port = typed_ports
            .iter()
            .find(|p| p.lucid_name == "data")
            .expect("data port");
        assert_eq!(
            data_port.bits, 20,
            "slot-1 override after type parameter must apply to W=20"
        );

        let unknown_first_tb = "module tb; logic clk; logic [15:0] data; typed_dut #(UNKNOWN_PKG_CONST, 16) dut (.clk(clk), .data(data)); endmodule\n";
        let unknown_overrides = sv_adapter::extract_sv_instance_param_overrides(
            Path::new("tb.sv"),
            unknown_first_tb,
            &[],
            &[],
            &[],
            "tb",
            "dut",
        );
        assert_eq!(
            unknown_overrides,
            vec![sv_adapter::SvParamOverride::Positional(1, 16)]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bench_hash_and_stamp_cache_invalidate_on_source_dump_tool_or_flag_change() {
        let dir = std::env::temp_dir().join(format!(
            "alchitry-sv-bench-cache-unit-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("dut.sv");
        let bench = dir.join("dut_tb.sv");
        std::fs::write(&src, "module dut; endmodule\n").unwrap();
        let bench_text = "module dut_tb; dut u0(); initial $finish; endmodule\n";
        std::fs::write(&bench, bench_text).unwrap();

        let h1 = super::bench_hash(
            std::slice::from_ref(&src),
            &[],
            &[],
            &[],
            &bench,
            bench_text,
            Simulator::Icarus,
            Trace::Fst,
            true,
            true,
            false,
            false,
            "/usr/bin/iverilog|100:1",
            &dir,
        );
        let h2 = super::bench_hash(
            std::slice::from_ref(&src),
            &[],
            &[],
            &[],
            &bench,
            bench_text,
            Simulator::Icarus,
            Trace::Fst,
            true,
            true,
            false,
            true,
            "/usr/bin/iverilog|100:1",
            &dir,
        );
        let h3 = super::bench_hash(
            std::slice::from_ref(&src),
            &[],
            &[],
            &[],
            &bench,
            bench_text,
            Simulator::Icarus,
            Trace::Fst,
            true,
            true,
            false,
            false,
            "/usr/bin/iverilog|200:2",
            &dir,
        );
        let h4 = super::bench_hash(
            std::slice::from_ref(&src),
            &[],
            &[],
            &[],
            &bench,
            bench_text,
            Simulator::Icarus,
            Trace::Fst,
            false,
            true,
            false,
            false,
            "/usr/bin/iverilog|100:1",
            &dir,
        );
        let h5 = super::bench_hash(
            std::slice::from_ref(&src),
            &[],
            &[("SIM_FAST".to_owned(), "1".to_owned())],
            &[],
            &bench,
            bench_text,
            Simulator::Icarus,
            Trace::Fst,
            true,
            true,
            false,
            false,
            "/usr/bin/iverilog|100:1",
            &dir,
        );
        assert_ne!(h1, h2, "dump-call flag must affect build cache hash");
        assert_ne!(
            h1, h3,
            "tool binary fingerprint must affect build cache hash"
        );
        assert_ne!(h1, h4, "effective trace flags must affect build cache hash");
        assert_ne!(h1, h5, "project defines must affect build cache hash");

        let stamp = dir.join(".built");
        let artifact = dir.join("dut_tb.vvp");
        assert!(!super::is_build_cache_hit(&stamp, &artifact, &h1));
        std::fs::write(&stamp, &h1).unwrap();
        assert!(!super::is_build_cache_hit(&stamp, &artifact, &h1));
        std::fs::write(&artifact, "compiled").unwrap();
        assert!(super::is_build_cache_hit(&stamp, &artifact, &h1));
        assert!(!super::is_build_cache_hit(&stamp, &artifact, &h2));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
