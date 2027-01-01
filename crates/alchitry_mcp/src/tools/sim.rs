use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    thread,
    time::Duration,
};

use alchitry_diagnostics::Severity;
use alchitry_project::Language;
use alchitry_sim::{
    BoardBinding, BoardSnapshot, InteractiveSim, SimCommand, SimOptions, SimulationRequest,
    Simulator, Trace, parse_simulator, resolve_simulator, run_project_tests_with_cancel, stage,
};
use alchitry_toolchain::Toolchain;
use alchitry_waveform::{SignalRole, ValueRadix, WaveGroup, WaveSignal, format_time_ps};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    protocol::ToolOutcome,
    state::{InteractiveSimSession, ServerState, canonical_or_clone, has_extension},
    tools::project::serialize_diagnostics,
};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunSimArgs {
    project: Option<String>,
    #[serde(default)]
    tests: Vec<String>,
    filter: Option<String>,
    simulator: Option<String>,
    trace: Option<String>,
    out_dir: Option<String>,
    jobs: Option<usize>,
}

pub fn run_sim(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: RunSimArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let toolchain = match Toolchain::locate() {
        Ok(toolchain) => toolchain,
        Err(missing) => return ToolOutcome::error(missing.hint),
    };
    let simulator = match args.simulator.as_deref() {
        Some(raw) => match parse_simulator(raw) {
            Ok(sim) => Some(sim),
            Err(error) => return ToolOutcome::error(error),
        },
        None => None,
    };
    let trace = match args.trace.as_deref().unwrap_or("fst") {
        "fst" => Trace::Fst,
        "vcd" => Trace::Vcd,
        "none" => Trace::None,
        other => {
            return ToolOutcome::error(format!(
                "unknown trace format '{other}'; expected 'fst', 'vcd', or 'none'"
            ));
        }
    };
    let project_path = match state.resolve_project_path(args.project.as_deref()) {
        Ok(path) => path,
        Err(error) => return ToolOutcome::error(error),
    };
    if let Err(error) = state.load_project(&project_path, &[]) {
        return ToolOutcome::error(error);
    }

    let workspace = state.workspace_mut();
    let diagnostics = workspace.diagnostics();
    if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return ToolOutcome::error_with(json!({
            "error": "project has analysis errors; fix them before simulating",
            "diagnostics": serialize_diagnostics(workspace, &diagnostics),
        }));
    }

    let project_dir = project_path.parent().unwrap_or_else(|| Path::new("."));
    let mut python_tests = Vec::new();
    let mut sv_benches = Vec::new();

    if args.tests.is_empty() {
        for file in workspace.test_files() {
            match file.language {
                Language::Python => python_tests.push(canonical_or_clone(&file.path)),
                Language::SystemVerilog => sv_benches.push(canonical_or_clone(&file.path)),
                _ => {}
            }
        }
    } else {
        for raw in &args.tests {
            let candidate = PathBuf::from(raw);
            let full = if candidate.is_absolute() {
                candidate
            } else {
                project_dir.join(candidate)
            };
            let canonical = canonical_or_clone(&full);
            if has_extension(&canonical, "py") {
                python_tests.push(canonical);
            } else if has_extension(&canonical, "sv") || has_extension(&canonical, "v") {
                sv_benches.push(canonical);
            } else {
                return ToolOutcome::error(format!(
                    "unsupported test file '{}'; expected .py, .sv, or .v",
                    full.display()
                ));
            }
        }
    }

    if python_tests.is_empty() && sv_benches.is_empty() {
        return ToolOutcome::error(
            "no simulation test files found in project; register a test in tests/ or pass `tests`",
        );
    }

    let out_dir = args
        .out_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| project_dir.join("build").join("sim"));
    let options = SimOptions {
        simulator,
        trace,
        out_dir: out_dir.clone(),
        filter: args.filter,
        jobs: args.jobs.unwrap_or(1).max(1),
        ..SimOptions::default()
    };
    let cancelled = AtomicBool::new(false);

    let summary = match run_project_tests_with_cancel(
        SimulationRequest {
            workspace,
            output_directory: &out_dir,
            python_tests: &python_tests,
            system_verilog_benches: &sv_benches,
            toolchain: &toolchain,
            options: &options,
            cancelled: &cancelled,
        },
        &mut |_| {},
    ) {
        Ok(summary) => summary,
        Err(error) => return ToolOutcome::error(format!("simulation failed: {error}")),
    };

    for report in &summary.reports {
        state.record_trace_metadata(report);
    }

    let reports_json: Vec<Value> = summary
        .reports
        .iter()
        .map(|report| {
            json!({
                "file": report.file.display().to_string(),
                "name": report.name,
                "kind": report.kind,
                "status": report.status,
                "message": report.message,
                "traceback": report.traceback,
                "location": report.location.as_ref().map(|(p, line)| json!({
                    "file": p.display().to_string(),
                    "line": line,
                })),
                "simTimePs": report.sim_time_ps,
                "simTimeFormatted": format_time_ps(report.sim_time_ps),
                "wallMs": report.wall_ms,
                "waveform": report.waveform.as_ref().map(|p| p.display().to_string()),
                "targetModule": report.target_module,
                "output": report.output,
            })
        })
        .collect();

    ToolOutcome::ok(json!({
        "success": summary.success(),
        "passed": summary.passed,
        "failed": summary.failed,
        "errored": summary.errored,
        "skipped": summary.skipped,
        "reports": reports_json,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WaveformSignalsArgs {
    trace: String,
    filter: Option<String>,
    target_module: Option<String>,
    name_map: Option<String>,
    #[serde(default = "default_true")]
    include_children: bool,
    limit: Option<usize>,
}

fn default_true() -> bool {
    true
}

pub fn waveform_signals(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: WaveformSignalsArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let trace_path = PathBuf::from(&args.trace);
    let name_map_path = args.name_map.as_deref().map(Path::new);
    let waveform =
        match state.load_waveform_cached(&trace_path, args.target_module.as_deref(), name_map_path)
        {
            Ok(waveform) => waveform,
            Err(error) => return ToolOutcome::error(error),
        };

    let filter = args.filter.as_deref().map(str::to_ascii_lowercase);
    let limit = args.limit.unwrap_or(500).clamp(1, 5_000);
    let mut signals = Vec::new();
    let mut total_matched = 0usize;

    for group in &waveform.groups {
        collect_group_signals(
            group,
            &[],
            filter.as_deref(),
            args.include_children,
            limit,
            &mut total_matched,
            &mut signals,
        );
    }

    ToolOutcome::ok(json!({
        "trace": trace_path.display().to_string(),
        "durationPs": waveform.duration_ps(),
        "durationFormatted": format_time_ps(waveform.duration_ps()),
        "clockPeriodPs": waveform.clock_period_ps,
        "clockEdgeCount": waveform.clock_rising_edges_ps.len(),
        "totalMatched": total_matched,
        "truncated": total_matched > signals.len(),
        "signals": signals,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WaveformQueryArgs {
    trace: String,
    signals: Vec<String>,
    start_ps: Option<u64>,
    end_ps: Option<u64>,
    #[serde(default)]
    sample_times_ps: Vec<u64>,
    radix: Option<String>,
    max_transitions: Option<usize>,
    #[serde(default)]
    find_x_or_z: bool,
    target_module: Option<String>,
    name_map: Option<String>,
}

pub fn waveform_query(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: WaveformQueryArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    if args.signals.is_empty() {
        return ToolOutcome::error("waveform_query requires at least one signal name or path");
    }
    let radix_override = match args.radix.as_deref() {
        Some(raw) => match parse_radix(raw) {
            Ok(radix) => Some(radix),
            Err(error) => return ToolOutcome::error(error),
        },
        None => None,
    };
    let trace_path = PathBuf::from(&args.trace);
    let name_map_path = args.name_map.as_deref().map(Path::new);
    let waveform =
        match state.load_waveform_cached(&trace_path, args.target_module.as_deref(), name_map_path)
        {
            Ok(waveform) => waveform,
            Err(error) => return ToolOutcome::error(error),
        };

    let mut all_signals = Vec::new();
    for group in &waveform.groups {
        flatten_signals(group, &mut all_signals);
    }

    let start_ps = args.start_ps.unwrap_or(0);
    let end_ps = args.end_ps.unwrap_or(waveform.end_time_ps);
    let max_transitions = args.max_transitions.unwrap_or(100).clamp(1, 2_000);

    let mut results = Vec::new();
    let mut missing = Vec::new();

    for query in &args.signals {
        let Some(sig) = find_signal(&all_signals, query) else {
            missing.push(query.clone());
            continue;
        };
        let radix = radix_override.unwrap_or(sig.default_radix);
        let initial_value = sig
            .value_at(start_ps)
            .map(|value| value.format(radix, sig.signed));

        let mut transitions = Vec::new();
        let mut total_in_window = 0usize;
        let mut first_x_ps = None;
        let mut first_z_ps = None;

        for transition in &sig.transitions {
            if args.find_x_or_z {
                if first_x_ps.is_none() && transition.value.has_x() {
                    first_x_ps = Some(transition.time_ps);
                }
                if first_z_ps.is_none() && transition.value.has_z() {
                    first_z_ps = Some(transition.time_ps);
                }
            }
            if transition.time_ps < start_ps || transition.time_ps > end_ps {
                continue;
            }
            total_in_window += 1;
            if transitions.len() < max_transitions {
                transitions.push(json!({
                    "timePs": transition.time_ps,
                    "time": format_time_ps(transition.time_ps),
                    "value": transition.value.format(radix, sig.signed),
                    "hasX": transition.value.has_x(),
                    "hasZ": transition.value.has_z(),
                }));
            }
        }

        let samples: Vec<Value> = args
            .sample_times_ps
            .iter()
            .map(|&time_ps| {
                let value = sig
                    .value_at(time_ps)
                    .map(|val| val.format(radix, sig.signed));
                json!({
                    "timePs": time_ps,
                    "time": format_time_ps(time_ps),
                    "value": value,
                    "prevEdgePs": sig.prev_edge(time_ps),
                    "nextEdgePs": sig.next_edge(time_ps),
                })
            })
            .collect();

        results.push(json!({
            "query": query,
            "name": sig.name,
            "fullPath": sig.full_path,
            "bits": sig.bits,
            "signed": sig.signed,
            "radix": radix.label(),
            "valueAtStart": initial_value,
            "transitionsInWindow": total_in_window,
            "truncated": total_in_window > transitions.len(),
            "transitions": transitions,
            "samples": samples,
            "firstXPs": first_x_ps,
            "firstZPs": first_z_ps,
        }));
    }

    ToolOutcome::ok(json!({
        "trace": trace_path.display().to_string(),
        "durationPs": waveform.duration_ps(),
        "clockPeriodPs": waveform.clock_period_ps,
        "window": {
            "startPs": start_ps,
            "endPs": end_ps,
        },
        "signals": results,
        "notFound": missing,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoardSimArgs {
    action: String,
    session_id: Option<String>,
    project: Option<String>,
    simulator: Option<String>,
    rate_hz: Option<u64>,
    // command parameters
    reset: Option<bool>,
    button: Option<usize>,
    dip_bank: Option<usize>,
    dip_index: Option<usize>,
    pressed: Option<bool>,
    paused: Option<bool>,
    wait_ms: Option<u64>,
}

pub fn board_sim(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: BoardSimArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };

    match args.action.as_str() {
        "list" => ToolOutcome::ok(json!({
            "sessions": state.interactive_sim_ids(),
        })),
        "start" => {
            let toolchain = match Toolchain::locate() {
                Ok(toolchain) => toolchain,
                Err(missing) => return ToolOutcome::error(missing.hint),
            };
            let explicit_simulator = match args.simulator.as_deref() {
                Some(raw) => match parse_simulator(raw) {
                    Ok(sim) => Some(sim),
                    Err(error) => return ToolOutcome::error(error),
                },
                None => None,
            };
            let simulator = resolve_simulator(explicit_simulator, None, Simulator::Icarus);
            if let Err(error) = alchitry_sim::require(simulator, &toolchain, false) {
                return ToolOutcome::error(error);
            }
            let project_path = match state.resolve_project_path(args.project.as_deref()) {
                Ok(path) => path,
                Err(error) => return ToolOutcome::error(error),
            };
            if let Err(error) = state.load_project(&project_path, &[]) {
                return ToolOutcome::error(error);
            }
            let workspace = state.workspace_mut();
            let diagnostics = workspace.diagnostics();
            if diagnostics.iter().any(|d| d.severity == Severity::Error) {
                return ToolOutcome::error_with(json!({
                    "error": "project has analysis errors; fix them before starting board simulation",
                    "diagnostics": serialize_diagnostics(workspace, &diagnostics),
                }));
            }
            let binding = match BoardBinding::from_project(workspace) {
                Ok(binding) => binding,
                Err(error) => {
                    return ToolOutcome::error(format!(
                        "failed to derive board pin bindings: {error}"
                    ));
                }
            };
            let stage_dir = project_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("build")
                .join("board_sim");
            let staged = match stage(workspace, &stage_dir) {
                Ok(staged) => staged,
                Err(error) => {
                    return ToolOutcome::error(format!("failed to stage design: {error}"));
                }
            };
            let rate_hz = args.rate_hz.unwrap_or(10_000).max(1);
            let sim = match InteractiveSim::start(
                &staged,
                binding.clone(),
                &toolchain,
                simulator,
                rate_hz,
            ) {
                Ok(sim) => sim,
                Err(error) => {
                    return ToolOutcome::error(format!(
                        "failed to start interactive simulation: {error}"
                    ));
                }
            };
            if let Some(wait_ms) = args.wait_ms {
                thread::sleep(Duration::from_millis(wait_ms.min(5_000)));
            }
            let snapshot = sim.snapshot();
            let session_id = state.next_handle("sim");
            state.insert_interactive_sim(
                session_id.clone(),
                InteractiveSimSession {
                    project_path: project_path.clone(),
                    sim,
                },
            );
            ToolOutcome::ok(json!({
                "sessionId": session_id,
                "project": project_path.display().to_string(),
                "topModule": binding.top_module,
                "board": binding.board.map(|b| b.name()),
                "hasIoElement": binding.io.is_some(),
                "simulator": simulator_str(simulator),
                "snapshot": board_snapshot_json(&snapshot),
            }))
        }
        "command" | "snapshot" => {
            let Some(session_id) = args.session_id.as_deref() else {
                return ToolOutcome::error("`sessionId` is required");
            };
            let Some(session) = state.interactive_sim(session_id) else {
                return ToolOutcome::error(format!("unknown board_sim session '{session_id}'"));
            };
            if args.action == "command" {
                if let Some(paused) = args.paused {
                    session.sim.send(if paused {
                        SimCommand::Pause
                    } else {
                        SimCommand::Resume
                    });
                }
                if let Some(rate_hz) = args.rate_hz {
                    session.sim.send(SimCommand::SetRate(rate_hz.max(1)));
                }
                if let Some(reset) = args.reset {
                    session.sim.send(SimCommand::Reset(reset));
                }
                if let Some(button) = args.button {
                    let pressed = args.pressed.unwrap_or(true);
                    session.sim.send(SimCommand::Button(button, pressed));
                }
                if let (Some(bank), Some(index)) = (args.dip_bank, args.dip_index) {
                    let on = args.pressed.unwrap_or(true);
                    session.sim.send(SimCommand::Dip(bank, index, on));
                }
                let wait_ms = args.wait_ms.unwrap_or(50).min(5_000);
                if wait_ms > 0 {
                    thread::sleep(Duration::from_millis(wait_ms));
                }
            }
            let snapshot = session.sim.snapshot();
            ToolOutcome::ok(json!({
                "sessionId": session_id,
                "project": session.project_path.display().to_string(),
                "snapshot": board_snapshot_json(&snapshot),
            }))
        }
        "restart" => {
            let Some(session_id) = args.session_id.as_deref() else {
                return ToolOutcome::error("`sessionId` is required");
            };
            let Some(session) = state.interactive_sim(session_id) else {
                return ToolOutcome::error(format!("unknown board_sim session '{session_id}'"));
            };
            session.sim.send(SimCommand::Restart);
            let wait_ms = args.wait_ms.unwrap_or(50).min(5_000);
            if wait_ms > 0 {
                thread::sleep(Duration::from_millis(wait_ms));
            }
            ToolOutcome::ok(json!({
                "sessionId": session_id,
                "snapshot": board_snapshot_json(&session.sim.snapshot()),
            }))
        }
        "stop" => {
            let Some(session_id) = args.session_id.as_deref() else {
                return ToolOutcome::error("`sessionId` is required");
            };
            if state.remove_interactive_sim(session_id).is_none() {
                return ToolOutcome::error(format!("unknown board_sim session '{session_id}'"));
            }
            ToolOutcome::ok(json!({
                "sessionId": session_id,
                "stopped": true,
            }))
        }
        other => ToolOutcome::error(format!(
            "unknown board_sim action '{other}'; expected one of: start, command, snapshot, restart, stop, list"
        )),
    }
}

fn collect_group_signals(
    group: &WaveGroup,
    parent_groups: &[&str],
    filter: Option<&str>,
    include_children: bool,
    limit: usize,
    total_matched: &mut usize,
    out: &mut Vec<Value>,
) {
    let mut group_path = parent_groups.to_vec();
    group_path.push(&group.label);
    let group_label = group_path.join("/");

    for signal in &group.signals {
        visit_signal(
            signal,
            &group_label,
            filter,
            include_children,
            limit,
            total_matched,
            out,
        );
    }
    for sub in &group.subgroups {
        collect_group_signals(
            sub,
            &group_path,
            filter,
            include_children,
            limit,
            total_matched,
            out,
        );
    }
}

fn visit_signal(
    signal: &WaveSignal,
    group_label: &str,
    filter: Option<&str>,
    include_children: bool,
    limit: usize,
    total_matched: &mut usize,
    out: &mut Vec<Value>,
) {
    let matches = filter.is_none_or(|needle| {
        signal.name.to_ascii_lowercase().contains(needle)
            || signal.full_path.to_ascii_lowercase().contains(needle)
            || group_label.to_ascii_lowercase().contains(needle)
    });
    if matches {
        *total_matched += 1;
        if out.len() < limit {
            out.push(json!({
                "group": group_label,
                "name": signal.name,
                "fullPath": signal.full_path,
                "bits": signal.bits,
                "signed": signal.signed,
                "role": signal_role_str(signal.role()),
                "isClock": signal.is_clock(),
                "isStatic": signal.is_static(),
                "defaultRadix": signal.default_radix.label(),
                "transitionCount": signal.transitions.transition_count(),
                "childCount": signal.children.len(),
            }));
        }
    }
    if include_children {
        for child in &signal.children {
            visit_signal(
                child,
                group_label,
                filter,
                include_children,
                limit,
                total_matched,
                out,
            );
        }
    }
}

fn flatten_signals<'a>(group: &'a WaveGroup, out: &mut Vec<&'a WaveSignal>) {
    for signal in &group.signals {
        flatten_signal_tree(signal, out);
    }
    for sub in &group.subgroups {
        flatten_signals(sub, out);
    }
}

fn flatten_signal_tree<'a>(signal: &'a WaveSignal, out: &mut Vec<&'a WaveSignal>) {
    out.push(signal);
    for child in &signal.children {
        flatten_signal_tree(child, out);
    }
}

fn find_signal<'a>(signals: &[&'a WaveSignal], query: &str) -> Option<&'a WaveSignal> {
    if let Some(&sig) = signals.iter().find(|s| s.full_path == query) {
        return Some(sig);
    }
    if let Some(&sig) = signals.iter().find(|s| s.name == query) {
        return Some(sig);
    }
    let suffix = format!(".{query}");
    signals
        .iter()
        .find(|s| s.full_path.ends_with(&suffix))
        .copied()
}

fn parse_radix(raw: &str) -> Result<ValueRadix, String> {
    match raw.to_ascii_lowercase().as_str() {
        "hex" | "h" => Ok(ValueRadix::Hex),
        "dec" | "unsigned" | "u" => Ok(ValueRadix::UnsignedDec),
        "signed" | "s" => Ok(ValueRadix::SignedDec),
        "bin" | "binary" | "b" => Ok(ValueRadix::Binary),
        "ascii" => Ok(ValueRadix::Ascii),
        "analog" => Ok(ValueRadix::Analog),
        other => Err(format!(
            "unknown radix '{other}'; expected hex, dec, signed, bin, ascii, or analog"
        )),
    }
}

fn signal_role_str(role: SignalRole) -> &'static str {
    match role {
        SignalRole::Input => "input",
        SignalRole::Output => "output",
        SignalRole::InOut => "inout",
        SignalRole::Internal => "internal",
        SignalRole::Clock => "clock",
    }
}

fn simulator_str(sim: Simulator) -> &'static str {
    match sim {
        Simulator::Icarus => "icarus",
        Simulator::Verilator => "verilator",
    }
}

fn board_snapshot_json(snapshot: &BoardSnapshot) -> Value {
    json!({
        "running": snapshot.running,
        "rateHz": snapshot.rate_hz,
        "totalCycles": snapshot.total_cycles,
        "leds": snapshot.leds,
        "io": snapshot.io.as_ref().map(|io| json!({
            "leds": io.leds,
            "segments": io.segments,
        })),
        "crashed": snapshot.crashed,
    })
}
