use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use alchitry_build::{
    Artix7Backend, BuildConfig, BuildError, BuildTimingStrategy, Ice40Backend, detect_icecube_dir,
    detect_vivado_dir, prepare_with_config, read_build_reports, read_timing_history,
    resolve_icecube_license, run_prepared,
};
use alchitry_toolchain::{
    CxxStatus, Platform, Store, Toolchain, detect_cxx, locate_openxc7, locate_ty,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    protocol::ToolOutcome,
    resources::{timing_to_json, timing_to_json_filtered, utilization_to_json},
    state::{BuildJob, BuildJobSnapshot, BuildPhase, ServerState},
    tools::project::serialize_diagnostics,
};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildStartArgs {
    project: Option<String>,
    #[serde(default)]
    oss: bool,
    vivado_path: Option<String>,
    icecube_path: Option<String>,
    icecube_license: Option<String>,
    jobs: Option<usize>,
    strategy: Option<String>,
    #[serde(default)]
    save_dcp: bool,
    #[serde(default)]
    skip_bitstream: bool,
    seed: Option<u64>,
}

pub fn build_start(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: BuildStartArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let project_path = match state.resolve_project_path(args.project.as_deref()) {
        Ok(path) => path,
        Err(error) => return ToolOutcome::error(error),
    };
    if let Err(error) = state.load_project(&project_path, &[]) {
        return ToolOutcome::error(error);
    }

    let build_dir = project_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("build");
    let mut config = BuildConfig::default();
    if args.oss {
        config.ice40_backend = Ice40Backend::OpenSource;
        config.artix7_backend = Artix7Backend::OpenSource;
    }
    config.vivado_path = args.vivado_path.map(PathBuf::from);
    config.icecube_path = args.icecube_path.map(PathBuf::from);
    config.icecube_license = args.icecube_license.map(PathBuf::from);
    if let Some(jobs) = args.jobs {
        config.jobs = jobs.max(1);
    }
    if let Some(strategy) = args.strategy.as_deref() {
        config.timing_strategy = match strategy {
            "default" => BuildTimingStrategy::Default,
            "high_effort" | "high-effort" => BuildTimingStrategy::HighEffort,
            other => return ToolOutcome::error(format!("unknown strategy '{other}'")),
        };
    }
    config.always_save_vivado_checkpoint = args.save_dcp;
    config.skip_bitstream = args.skip_bitstream;
    config.nextpnr_seed = args.seed;

    let workspace = state.workspace_mut();
    let prepared = match prepare_with_config(workspace, &build_dir, &config) {
        Ok(prepared) => prepared,
        Err(BuildError::Diagnostics(diagnostics)) => {
            return ToolOutcome::error_with(json!({
                "error": "project has analysis errors; build was not started",
                "diagnostics": serialize_diagnostics(workspace, &diagnostics),
            }));
        }
        Err(BuildError::Translation(diagnostics)) => {
            return ToolOutcome::error_with(json!({
                "error": "Lucid translation failed; build was not started",
                "diagnostics": serialize_diagnostics(workspace, &diagnostics),
            }));
        }
        Err(error) => return ToolOutcome::error(format!("failed to prepare build: {error}")),
    };

    let build_id = state.next_handle("build");
    let board = prepared.board;
    let cancelled = Arc::new(AtomicBool::new(false));
    let job_state = Arc::new(Mutex::new(BuildJobSnapshot {
        id: build_id.clone(),
        project_path: project_path.clone(),
        board,
        build_dir: prepared.directory.clone(),
        phase: BuildPhase::Running,
        logs: Vec::new(),
        dropped_log_lines: 0,
        bitstream: None,
        timing: None,
        utilization: None,
        error: None,
    }));

    let worker_cancel = cancelled.clone();
    let worker_state = job_state.clone();
    thread::spawn(move || {
        let result = run_prepared(prepared, &config, &worker_cancel, |line| {
            if let Ok(mut guard) = worker_state.lock() {
                guard.push_log(line.to_owned());
            }
        });
        if let Ok(mut guard) = worker_state.lock() {
            match result {
                Ok(build_result) => {
                    guard.phase = BuildPhase::Succeeded;
                    guard.bitstream = build_result.bitstream;
                    guard.timing = build_result.timing;
                    guard.utilization = build_result.utilization;
                }
                Err(BuildError::Cancelled) => {
                    guard.phase = BuildPhase::Cancelled;
                    guard.error = Some("build was cancelled".to_owned());
                }
                Err(error) => {
                    guard.phase = BuildPhase::Failed;
                    guard.error = Some(error.to_string());
                }
            }
        }
    });

    state.register_build(
        build_id.clone(),
        BuildJob {
            cancelled,
            state: job_state,
        },
    );

    ToolOutcome::ok(json!({
        "buildId": build_id,
        "status": BuildPhase::Running.as_str(),
        "project": project_path.display().to_string(),
        "board": board.name(),
        "buildDir": build_dir.display().to_string(),
    }))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildStatusArgs {
    build_id: Option<String>,
    log_offset: Option<usize>,
    max_lines: Option<usize>,
}

pub fn build_status(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: BuildStatusArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let Some(build_id) = args.build_id.as_deref() else {
        let summaries: Vec<Value> = state
            .build_ids()
            .into_iter()
            .filter_map(|id| {
                let job = state.build(&id)?;
                let snap = job.state.lock().ok()?;
                Some(json!({
                    "buildId": snap.id,
                    "status": snap.phase.as_str(),
                    "project": snap.project_path.display().to_string(),
                    "board": snap.board.name(),
                    "logLines": snap.dropped_log_lines + snap.logs.len(),
                }))
            })
            .collect();
        return ToolOutcome::ok(json!({ "builds": summaries }));
    };

    let Some(job) = state.build(build_id) else {
        return ToolOutcome::error(format!("unknown buildId '{build_id}'"));
    };
    let snap = match job.state.lock() {
        Ok(guard) => guard.clone(),
        Err(_) => return ToolOutcome::error("build state lock was poisoned"),
    };

    let total_lines = snap.dropped_log_lines + snap.logs.len();
    let max_lines = args.max_lines.unwrap_or(200).clamp(1, 2_000);
    let requested_offset = args
        .log_offset
        .unwrap_or_else(|| total_lines.saturating_sub(max_lines));
    let effective_start = requested_offset.max(snap.dropped_log_lines);
    let slice_start = effective_start
        .saturating_sub(snap.dropped_log_lines)
        .min(snap.logs.len());
    let slice_end = (slice_start + max_lines).min(snap.logs.len());
    let lines = &snap.logs[slice_start..slice_end];
    let next_offset = snap.dropped_log_lines + slice_end;

    ToolOutcome::ok(json!({
        "buildId": snap.id,
        "status": snap.phase.as_str(),
        "project": snap.project_path.display().to_string(),
        "board": snap.board.name(),
        "buildDir": snap.build_dir.display().to_string(),
        "bitstream": snap.bitstream.as_ref().map(|p| p.display().to_string()),
        "timing": snap.timing.as_ref().map(timing_to_json),
        "utilization": snap.utilization.as_ref().map(utilization_to_json),
        "error": snap.error,
        "logs": {
            "offset": effective_start,
            "nextOffset": next_offset,
            "totalLines": total_lines,
            "droppedLines": snap.dropped_log_lines,
            "lines": lines,
        }
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildCancelArgs {
    build_id: String,
}

pub fn build_cancel(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: BuildCancelArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let Some(job) = state.build(&args.build_id) else {
        return ToolOutcome::error(format!("unknown buildId '{}'", args.build_id));
    };
    job.cancelled.store(true, Ordering::SeqCst);
    let phase = job
        .state
        .lock()
        .map(|s| s.phase.as_str())
        .unwrap_or("unknown");
    ToolOutcome::ok(json!({
        "buildId": args.build_id,
        "cancellationRequested": true,
        "currentStatus": phase,
    }))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetTimingReportArgs {
    project: Option<String>,
    max_paths: Option<usize>,
    #[serde(default)]
    failing_only: bool,
    include_hops: Option<bool>,
    module: Option<String>,
}

pub fn get_timing_report(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: GetTimingReportArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let project_path = match state.resolve_project_path(args.project.as_deref()) {
        Ok(path) => path,
        Err(error) => return ToolOutcome::error(error),
    };
    let info = match state.load_project(&project_path, &[]) {
        Ok(info) => info,
        Err(error) => return ToolOutcome::error(error),
    };
    let Some(board) = info.board else {
        return ToolOutcome::error("project does not specify a board");
    };
    let build_dir = project_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("build");
    let reports = read_build_reports(&build_dir, board, None);
    let Some(timing) = reports.timing else {
        return ToolOutcome::error(format!(
            "no timing report found in '{}'",
            build_dir.display()
        ));
    };
    let max_paths = args.max_paths.unwrap_or(25).clamp(1, 200);
    let include_hops = args.include_hops.unwrap_or(true);
    let history = read_timing_history(&build_dir);
    ToolOutcome::ok(json!({
        "project": project_path.display().to_string(),
        "board": board.name(),
        "timing": timing_to_json_filtered(
            &timing,
            max_paths,
            args.failing_only,
            include_hops,
            args.module.as_deref(),
        ),
        "history": history,
    }))
}

pub fn toolchain_status(_state: &mut ServerState, _args: Value) -> ToolOutcome {
    let platform = Platform::host()
        .map(|p| p.key().to_owned())
        .unwrap_or_else(|e| format!("unknown ({e})"));
    let located = Toolchain::locate();
    let active_root = located
        .as_ref()
        .ok()
        .map(|toolchain| toolchain.installed.root.clone());

    let mut stores = vec![Store::user()];
    let dev = Store::dev();
    if dev.root().exists() {
        stores.push(dev);
    }
    let mut installs = Vec::new();
    for store in stores {
        for installed in store.list() {
            installs.push(json!({
                "id": installed.id,
                "release": installed.release.date,
                "profiles": installed
                    .profiles
                    .iter()
                    .map(|p| format!("{p:?}").to_ascii_lowercase())
                    .collect::<Vec<_>>(),
                "active": active_root.as_deref() == Some(installed.root.as_path()),
                "root": installed.root.display().to_string(),
            }));
        }
    }

    let cxx = match located.as_ref() {
        Ok(toolchain) => toolchain.cxx.clone(),
        Err(_) => detect_cxx(),
    };
    let cxx_json = match cxx {
        CxxStatus::Available { cxx, make, version } => json!({
            "available": true,
            "cxx": cxx.display().to_string(),
            "make": make.display().to_string(),
            "version": version,
        }),
        CxxStatus::Missing { reason } => json!({
            "available": false,
            "detail": reason,
        }),
    };

    let vivado_dir = detect_vivado_dir();
    let icecube_dir = detect_icecube_dir();
    let icecube_license = resolve_icecube_license(None).ok().flatten();
    let openxc7 = locate_openxc7().map(|o| {
        json!({
            "version": o.version,
            "root": o.root.display().to_string(),
        })
    });
    let ty = locate_ty().map(|binary| {
        json!({
            "path": binary.path.display().to_string(),
        })
    });

    ToolOutcome::ok(json!({
        "platform": platform,
        "ossCadSuite": {
            "active": located.as_ref().ok().map(|t| t.installed.id.clone()),
            "activeRoot": active_root.as_ref().map(|p| p.display().to_string()),
            "missingHint": located.as_ref().err().map(|m| m.hint.clone()),
            "installs": installs,
        },
        "verilatorCompiler": cxx_json,
        "openxc7": openxc7,
        "ty": ty,
        "vivado": {
            "detected": vivado_dir.is_some(),
            "path": vivado_dir.map(|p| p.display().to_string()),
        },
        "icecube2": {
            "detected": icecube_dir.is_some(),
            "path": icecube_dir.map(|p| p.display().to_string()),
            "license": icecube_license.map(|p| p.display().to_string()),
        }
    }))
}
