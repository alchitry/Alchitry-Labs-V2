use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::atomic::AtomicBool,
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_toolchain::process;

use crate::{
    Artix7Backend, BuildConfig, BuildError, BuildResult, Ice40Backend, PreparedBuild,
    TIMING_REPORT_FILE, TimingPath, TimingSummary, TimingToolchain, UtilizationSummary,
    VIVADO_TIMING_META_FILE, apply_name_map_to_timing, diagnose_timing_summary,
    freshness::{build_meta_path, write_build_meta_with_timing},
    icecube, icestorm, parse_icecube_timing, parse_icecube_utilization, parse_nextpnr_report,
    parse_vivado_clock_interaction, parse_vivado_paths, parse_vivado_timing,
    parse_vivado_timing_meta, parse_vivado_utilization, record_timing_history, tools, xray,
};

#[derive(Clone, Debug, Default)]
pub struct BuildReports {
    pub timing: Option<TimingSummary>,
    pub utilization: Option<UtilizationSummary>,
}

pub fn read_build_reports(
    directory: &Path,
    board: Board,
    captured_output: Option<&str>,
) -> BuildReports {
    read_build_reports_with_name_map(directory, board, captured_output, None, None)
}

/// Returns true when the build directory has no `source/name_map.json`, has no indexed
/// modules (e.g. a pre-Phase-5 SV-only build), or its `name_map.json` was produced before
/// `SignalShape` metadata was recorded.
pub fn build_name_map_needs_shapes(directory: &Path) -> bool {
    build_name_map_needs_refresh(directory, false)
}

/// Like [`build_name_map_needs_shapes`], additionally returning `true` when the workspace
/// contains SystemVerilog sources (`expect_sv_modules == true`) but the on-disk
/// `source/name_map.json` was generated before `sv_modules` indexing was introduced.
pub fn build_name_map_needs_refresh(directory: &Path, expect_sv_modules: bool) -> bool {
    let Some(map) = fs::read_to_string(directory.join("source").join("name_map.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<lucid_sv::NameMap>(&text).ok())
    else {
        return true;
    };
    if map.modules.is_empty() && map.sv_modules.is_empty() {
        return true;
    }
    if expect_sv_modules && map.sv_modules.is_empty() {
        return true;
    }
    !map.all_modules()
        .flat_map(|m| &m.signals)
        .any(|s| s.shape.is_some())
}

/// Reads build timing/utilization reports, merging missing `SignalShape` metadata and
/// `sv_modules` entries from `live_name_map` into an older on-disk `source/name_map.json`
/// (or using `live_name_map` directly if no on-disk `name_map.json` exists).
pub fn read_build_reports_with_live_name_map(
    directory: &Path,
    board: Board,
    captured_output: Option<&str>,
    live_name_map: Option<&lucid_sv::NameMap>,
) -> BuildReports {
    let merged = match (
        fs::read_to_string(directory.join("source").join("name_map.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<lucid_sv::NameMap>(&text).ok()),
        live_name_map,
    ) {
        (Some(mut disk), Some(live)) => {
            enrich_name_map_shapes(&mut disk, live);
            Some(disk)
        }
        (Some(disk), None) => Some(disk),
        (None, Some(live)) => Some(live.clone()),
        (None, None) => None,
    };
    read_build_reports_with_name_map(directory, board, captured_output, merged.as_ref(), None)
}

fn enrich_name_map_shapes(target: &mut lucid_sv::NameMap, live: &lucid_sv::NameMap) {
    enrich_module_list_shapes(&mut target.modules, &live.modules);
    enrich_module_list_shapes(&mut target.sv_modules, &live.sv_modules);
    for live_sv in &live.sv_modules {
        if !target
            .sv_modules
            .iter()
            .any(|existing| existing.sv_module == live_sv.sv_module)
        {
            target.sv_modules.push(live_sv.clone());
        }
    }
}

fn enrich_module_list_shapes(
    target_modules: &mut [lucid_sv::ModuleName],
    live_modules: &[lucid_sv::ModuleName],
) {
    for module in target_modules {
        let Some(live_module) = live_modules
            .iter()
            .find(|m| m.lucid_module == module.lucid_module || m.sv_module == module.sv_module)
        else {
            continue;
        };
        for signal in &mut module.signals {
            if signal.shape.is_some() {
                continue;
            }
            if let Some(live_sig) = live_module
                .signals
                .iter()
                .find(|s| s.sv_name == signal.sv_name || s.lucid_name == signal.lucid_name)
                && live_sig.shape.is_some()
            {
                signal.shape = live_sig.shape.clone();
            }
        }
    }
}

fn read_build_reports_with_name_map(
    directory: &Path,
    board: Board,
    captured_output: Option<&str>,
    name_map: Option<&lucid_sv::NameMap>,
    sv_top: Option<&str>,
) -> BuildReports {
    let loaded_name_map = if name_map.is_none() {
        fs::read_to_string(directory.join("source").join("name_map.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<lucid_sv::NameMap>(&text).ok())
    } else {
        None
    };
    let effective_name_map = name_map.or(loaded_name_map.as_ref());

    let nextpnr_path = directory.join("alchitry_nextpnr.json");
    if let Ok(text) = fs::read_to_string(&nextpnr_path) {
        let (mut timing, utilization) = parse_nextpnr_report(&text);
        if !timing.clocks.is_empty()
            || !timing.paths.is_empty()
            || !utilization.resources.is_empty()
        {
            timing.toolchain = if board.family() == FpgaFamily::Artix7 {
                TimingToolchain::NextpnrXilinx
            } else {
                TimingToolchain::NextpnrIce40
            };
            timing.raw_report_paths.push(nextpnr_path);
            if let Some(map) = effective_name_map {
                apply_name_map_to_timing(&mut timing, map, sv_top);
            }
            diagnose_timing_summary(&mut timing);
            timing.finalize();
            return BuildReports {
                timing: (!timing.clocks.is_empty() || !timing.paths.is_empty()).then_some(timing),
                utilization: (!utilization.resources.is_empty()).then_some(utilization),
            };
        }
    }
    let (timing_path, utilization_path) = find_report_paths(directory);
    let timing = timing_path
        .and_then(|path| fs::read_to_string(&path).ok().map(|text| (path, text)))
        .map(|(path, text)| {
            let mut summary = if board.family() == FpgaFamily::Artix7 {
                let mut s = parse_vivado_timing(&text);
                s.raw_report_paths.push(path);
                enrich_vivado_timing(directory, &mut s);
                s
            } else {
                let mut s = parse_icecube_timing(&text);
                if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_post_route_timing_report_name)
                {
                    s.report_stage = crate::TimingReportStage::PostRoute;
                }
                s.raw_report_paths.push(path);
                s
            };
            if let Some(map) = effective_name_map {
                apply_name_map_to_timing(&mut summary, map, sv_top);
            }
            diagnose_timing_summary(&mut summary);
            summary.finalize();
            summary
        })
        .or_else(|| TimingSummary::read_from_build_dir(directory));
    let utilization_report = utilization_path
        .and_then(|path| fs::read_to_string(path).ok())
        .map(|text| {
            if board.family() == FpgaFamily::Artix7 {
                parse_vivado_utilization(&text)
            } else {
                parse_icecube_utilization(&text)
            }
        })
        .filter(|summary| !summary.resources.is_empty());
    let utilization = utilization_report.or_else(|| {
        if board.family() == FpgaFamily::Artix7 {
            None
        } else {
            captured_output
                .map(parse_icecube_utilization)
                .filter(|summary| !summary.resources.is_empty())
        }
    });
    BuildReports {
        timing,
        utilization,
    }
}

fn enrich_vivado_timing(directory: &Path, summary: &mut TimingSummary) {
    let failing_path = directory.join("timing_failing_paths.rpt");
    if let Ok(failing_text) = fs::read_to_string(&failing_path) {
        summary.raw_report_paths.push(failing_path);
        let detailed_paths = parse_vivado_paths(&failing_text);
        if !detailed_paths.is_empty() {
            merge_vivado_paths(&mut summary.paths, detailed_paths);
        }
    }
    let ci_path = directory.join("clock_interaction_routed.rpt");
    if let Ok(ci_text) = fs::read_to_string(&ci_path) {
        summary.raw_report_paths.push(ci_path);
        summary.clock_interactions = parse_vivado_clock_interaction(&ci_text);
    }
    let fanout_path = directory.join("high_fanout_routed.rpt");
    if fanout_path.is_file() {
        summary.raw_report_paths.push(fanout_path);
    }
    let meta_path = directory.join(VIVADO_TIMING_META_FILE);
    if let Ok(meta_text) = fs::read_to_string(&meta_path)
        && let Some(outcome) = parse_vivado_timing_meta(&meta_text)
    {
        summary.post_route_phys_opt = Some(outcome);
    }
    let dcp_path = directory.join("routed.dcp");
    if dcp_path.is_file() {
        summary.checkpoint_path = Some(dcp_path);
    }
}

fn merge_vivado_paths(existing: &mut Vec<TimingPath>, detailed: Vec<TimingPath>) {
    // Detailed failing paths (from `report_timing -path_type full_clock_expanded -input_pins`)
    // have richer hop tables; put them first, then append any non-duplicate summary paths.
    let mut merged = detailed;
    for candidate in existing.drain(..) {
        let duplicate = merged.iter().any(|p| {
            p.check_type == candidate.check_type
                && p.source == candidate.source
                && p.destination == candidate.destination
        });
        if !duplicate {
            merged.push(candidate);
        }
    }
    for (idx, path) in merged.iter_mut().enumerate() {
        path.index = idx + 1;
    }
    *existing = merged;
}

pub fn board_bin_path(build_dir: impl AsRef<Path>, board: Board) -> PathBuf {
    build_dir
        .as_ref()
        .join(format!("{}.bin", sanitized_board_name(board)))
}

/// Returns the canonical built bitstream path for `board` inside `build_dir`:
/// `<sanitized_board>.bit` for Xilinx Artix-7 boards and `<sanitized_board>.bin`
/// for Lattice iCE40 boards.
pub fn board_bitstream_path(build_dir: impl AsRef<Path>, board: Board) -> PathBuf {
    let extension = board_bitstream_extension(board);
    build_dir
        .as_ref()
        .join(format!("{}.{extension}", sanitized_board_name(board)))
}

fn board_bitstream_extension(board: Board) -> &'static str {
    match board.family() {
        FpgaFamily::Artix7 => "bit",
        FpgaFamily::Ice40 => "bin",
    }
}

pub(crate) fn run_prepared(
    prepared: PreparedBuild,
    config: &BuildConfig,
    cancelled: &AtomicBool,
    mut output: impl FnMut(&str),
) -> Result<BuildResult, BuildError> {
    let mut captured_output = String::new();
    let mut capture_output = |line: &str| {
        captured_output.push_str(line);
        captured_output.push('\n');
        output(line);
    };
    for warning in &prepared.warnings {
        capture_output(warning);
    }
    let status = if prepared.board.family() == FpgaFamily::Artix7 {
        if config.artix7_backend == Artix7Backend::OpenSource {
            xray::build(&prepared, config, cancelled, &mut capture_output)?
        } else {
            remove_stale_open_source_outputs(&prepared.directory, prepared.board)?;
            remove_stale_timing_artifacts(&prepared.directory)?;
            let vivado = tools::resolve_vivado_executable(config.vivado_path.as_deref())?;
            let mut command = tools::vivado_command(&vivado, &prepared);
            run_tool(
                &mut command,
                "Vivado",
                &vivado,
                cancelled,
                &mut capture_output,
            )?
        }
    } else if config.ice40_backend == Ice40Backend::OpenSource {
        icestorm::build(&prepared, config, cancelled, &mut capture_output)?
    } else {
        remove_if_exists(&prepared.directory.join("alchitry_nextpnr.json"))?;
        remove_stale_timing_artifacts(&prepared.directory)?;
        remove_if_exists(&board_bitstream_path(&prepared.directory, prepared.board))?;
        remove_if_exists(&build_meta_path(&prepared.directory, prepared.board))?;
        let icecube_paths = tools::resolve_icecube_paths(config.icecube_path.as_deref())?;
        let license = tools::resolve_icecube_license(config.icecube_license.as_deref())?;
        let mut synthesis =
            tools::icecube_synthesis_command(&icecube_paths, license.as_deref(), &prepared)?;
        let synthesis_status = run_tool(
            &mut synthesis,
            "iCEcube2 synthesis",
            &icecube_paths.synpwrap,
            cancelled,
            &mut capture_output,
        )?;
        if !synthesis_status.success() {
            return Err(BuildError::ToolFailed {
                tool: "iCEcube2 synthesis".to_owned(),
                status: synthesis_status,
            });
        }
        icecube::run_backend(
            &icecube_paths,
            license.as_deref(),
            &prepared,
            cancelled,
            &mut capture_output,
        )?
    };
    drop(capture_output);
    if !status.success() {
        return Err(BuildError::ToolFailed {
            tool: if prepared.board.family() == FpgaFamily::Artix7 {
                "Vivado"
            } else {
                "iCEcube2"
            }
            .to_owned(),
            status,
        });
    }
    let reports = read_build_reports_with_name_map(
        &prepared.directory,
        prepared.board,
        Some(&captured_output),
        Some(&prepared.translation.name_map),
        Some(&prepared.sv_top),
    );
    if let Some(timing) = reports.timing.as_ref() {
        crate::debug_build::update_manifest_clock_freq_from_timing(&prepared.directory, timing);
        timing.write_to_build_dir(&prepared.directory);
        record_timing_history(
            &prepared.directory,
            prepared.board.name(),
            config.timing_strategy.as_str(),
            timing,
            reports.utilization.as_ref(),
        );
    }
    let expected_extension = board_bitstream_extension(prepared.board);
    let board_bitstream_destination = board_bitstream_path(&prepared.directory, prepared.board);
    let allow_direct_oss_output = match prepared.board.family() {
        FpgaFamily::Ice40 => config.ice40_backend == Ice40Backend::OpenSource,
        FpgaFamily::Artix7 => config.artix7_backend == Artix7Backend::OpenSource,
    };
    let bitstream = find_bitstream(
        &prepared,
        &board_bitstream_destination,
        allow_direct_oss_output,
    )
    .map(|bitstream| {
        if bitstream
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case(expected_extension))
        {
            if bitstream != board_bitstream_destination {
                fs::copy(&bitstream, &board_bitstream_destination)?;
            }
            write_build_meta_with_timing(
                &prepared.directory,
                prepared.board,
                &board_bitstream_destination,
                prepared.started_at,
                reports.timing.as_ref(),
            );
            Ok::<PathBuf, BuildError>(board_bitstream_destination)
        } else {
            Ok::<PathBuf, BuildError>(bitstream)
        }
    })
    .transpose()?;
    Ok(BuildResult {
        prepared,
        status,
        bitstream,
        timing: reports.timing,
        utilization: reports.utilization,
    })
}

fn run_tool(
    command: &mut Command,
    tool: &str,
    executable: &Path,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    process::run(command, cancelled, output).map_err(|error| match error {
        process::ProcessError::Io(io_error) if io_error.kind() == std::io::ErrorKind::NotFound => {
            BuildError::MissingTool {
                tool: tool.to_owned(),
                detail: format!(
                    "Could not start {tool} at `{}`: {io_error}",
                    executable.display()
                ),
            }
        }
        other => BuildError::from(other),
    })
}

pub(crate) fn sanitized_board_name(board: Board) -> String {
    board
        .name()
        .to_ascii_lowercase()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn remove_if_exists(path: &Path) -> Result<(), std::io::Error> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn remove_stale_timing_artifacts(directory: &Path) -> Result<(), std::io::Error> {
    for name in [
        TIMING_REPORT_FILE,
        VIVADO_TIMING_META_FILE,
        "timing_failing_paths.rpt",
        "clock_interaction_routed.rpt",
        "high_fanout_routed.rpt",
        "routed.dcp",
    ] {
        remove_if_exists(&directory.join(name))?;
    }
    Ok(())
}

fn remove_stale_open_source_outputs(directory: &Path, board: Board) -> Result<(), std::io::Error> {
    for path in [
        directory.join("alchitry_nextpnr.json"),
        directory.join("alchitry.bit"),
        directory.join("alchitry.bin"),
        board_bitstream_path(directory, board),
        board_bin_path(directory, board),
        build_meta_path(directory, board),
    ] {
        remove_if_exists(&path)?;
    }
    Ok(())
}

fn is_post_route_timing_report_name(name: &str) -> bool {
    name == "timing_summary_routed.rpt"
        || name.ends_with("_timing_summary_routed.rpt")
        || name.ends_with("_timing.rpt")
}

#[cfg(test)]
fn is_timing_report_name(name: &str) -> bool {
    is_post_route_timing_report_name(name) || name.ends_with(".srr")
}

fn find_report_paths(directory: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let direct_timing = directory.join("timing_summary_routed.rpt");
    let mut timing = direct_timing.is_file().then_some(direct_timing);
    let direct_utilization = directory.join("utilization_routed.rpt");
    let mut utilization_routed = direct_utilization.is_file().then_some(direct_utilization);
    if timing.is_some() && utilization_routed.is_some() {
        return (timing, utilization_routed);
    }

    let mut srr_fallback: Option<PathBuf> = None;
    let mut placer_log: Option<PathBuf> = None;
    let mut pending = VecDeque::from([directory.to_path_buf()]);
    while let Some(dir) = pending.pop_front() {
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries = read_dir.filter_map(Result::ok).collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.path());
        for entry in entries {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                if let Some(name) = entry.file_name().to_str()
                    && matches!(name, ".Xil" | "source" | "constraint")
                {
                    continue;
                }
                pending.push_back(path);
            } else if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                if timing.is_none() && is_post_route_timing_report_name(name) {
                    timing = Some(path.clone());
                } else if srr_fallback.is_none() && name.ends_with(".srr") {
                    srr_fallback = Some(path.clone());
                }
                if utilization_routed.is_none() && name == "utilization_routed.rpt" {
                    utilization_routed = Some(path.clone());
                } else if placer_log.is_none() && name == "placer.log" {
                    placer_log = Some(path);
                }
                if timing.is_some() && utilization_routed.is_some() {
                    return (timing, utilization_routed);
                }
            }
        }
    }
    (timing.or(srr_fallback), utilization_routed.or(placer_log))
}

#[cfg(test)]
fn find_timing_report(directory: &Path) -> Option<PathBuf> {
    let direct = directory.join("timing_summary_routed.rpt");
    if direct.is_file() {
        return Some(direct);
    }
    find_file(directory, is_post_route_timing_report_name)
        .or_else(|| find_file(directory, is_timing_report_name))
}

#[cfg(test)]
fn find_utilization_report(directory: &Path) -> Option<PathBuf> {
    let direct = directory.join("utilization_routed.rpt");
    if direct.is_file() {
        return Some(direct);
    }
    find_file(directory, |name| name == "utilization_routed.rpt")
        .or_else(|| find_file(directory, |name| name == "placer.log"))
}

fn find_bitstream(
    prepared: &PreparedBuild,
    board_bitstream_destination: &Path,
    allow_direct_oss_output: bool,
) -> Option<PathBuf> {
    if allow_direct_oss_output && board_bitstream_destination.is_file() {
        return Some(board_bitstream_destination.to_path_buf());
    }
    if prepared.board.family() == FpgaFamily::Artix7 {
        for candidate in [
            prepared.directory.join("alchitry.bit"),
            prepared.directory.join("alchitry.bin"),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    } else {
        let bitmap = prepared
            .directory
            .join("alchitry_imp")
            .join("sbt")
            .join("outputs")
            .join("bitmap")
            .join(format!("{}_bitmap.bin", prepared.sv_top));
        if bitmap.is_file() {
            return Some(bitmap);
        }
    }
    find_file_path(&prepared.directory, |path| {
        path != board_bitstream_destination
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".bit") || name.ends_with(".bin"))
    })
}

#[cfg(test)]
fn find_file(directory: &Path, predicate: impl Fn(&str) -> bool) -> Option<PathBuf> {
    find_file_path(directory, |path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(&predicate)
    })
}

fn find_file_path(directory: &Path, predicate: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut pending = VecDeque::from([directory.to_path_buf()]);
    while let Some(directory) = pending.pop_front() {
        let Ok(read_dir) = fs::read_dir(directory) else {
            continue;
        };
        let mut entries = read_dir.filter_map(Result::ok).collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.path());
        for entry in entries {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                pending.push_back(path);
            } else if predicate(&path) {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
        time::SystemTime,
    };

    use alchitry_boards::Board;

    use super::{
        board_bin_path, board_bitstream_path, find_bitstream, find_timing_report,
        find_utilization_report, read_build_reports, remove_stale_open_source_outputs,
        sanitized_board_name,
    };
    use crate::{PreparedBuild, freshness::build_meta_path};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-runner-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fixture_prepared(root: &Path, board: Board) -> PreparedBuild {
        PreparedBuild {
            directory: root.to_path_buf(),
            source_directory: root.join("source"),
            constraint_directory: root.join("constraint"),
            sources: Vec::new(),
            include_dirs: Vec::new(),
            defines: Vec::new(),
            board,
            top: "alchitry_top".to_owned(),
            sv_top: "alchitry_top".to_owned(),
            script: root.join("project.tcl"),
            translation: lucid_sv::Translation {
                files: Vec::new(),
                name_map: lucid_sv::NameMap::default(),
                diagnostics: Vec::new(),
                hls_reports: Vec::new(),
            },
            started_at: SystemTime::UNIX_EPOCH,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn board_bitstream_path_and_sanitized_board_name_normalize_board_names() {
        assert_eq!(sanitized_board_name(Board::Cu), "alchitry_cu");
        assert_eq!(sanitized_board_name(Board::AuV2T50), "alchitry_au_v2_50t");
        assert_eq!(sanitized_board_name(Board::AuPlus), "alchitry_au_");
        assert_eq!(
            board_bin_path(Path::new("/project/build"), Board::Cu),
            PathBuf::from("/project/build/alchitry_cu.bin")
        );
        assert_eq!(
            board_bitstream_path(Path::new("/project/build"), Board::Cu),
            PathBuf::from("/project/build/alchitry_cu.bin")
        );
        assert_eq!(
            board_bitstream_path(Path::new("/project/build"), Board::CuV2),
            PathBuf::from("/project/build/alchitry_cu_v2.bin")
        );
        assert_eq!(
            board_bitstream_path(Path::new("/project/build"), Board::Au),
            PathBuf::from("/project/build/alchitry_au.bit")
        );
        assert_eq!(
            board_bitstream_path(Path::new("/project/build"), Board::AuV2T50),
            PathBuf::from("/project/build/alchitry_au_v2_50t.bit")
        );
        assert_eq!(
            board_bitstream_path(Path::new("/project/build"), Board::PtV2T100),
            PathBuf::from("/project/build/alchitry_pt_v2_100t.bit")
        );
    }

    #[test]
    fn find_bitstream_prefers_fresh_icecube_bitmap_over_stale_board_copy() {
        let temp = TempDir::new("icecube-bit");
        let root = temp.path();
        let bitmap_dir = root.join("alchitry_imp/sbt/outputs/bitmap");
        fs::create_dir_all(&bitmap_dir).unwrap();
        let fresh_bitmap = bitmap_dir.join("alchitry_top_bitmap.bin");
        let stale_copy = root.join("alchitry_cu.bin");
        fs::write(&fresh_bitmap, "new").unwrap();
        fs::write(&stale_copy, "old").unwrap();

        let prepared = fixture_prepared(root, Board::Cu);
        assert_eq!(
            find_bitstream(&prepared, &stale_copy, false),
            Some(fresh_bitmap)
        );
    }

    #[test]
    fn find_bitstream_handles_direct_oss_output_artix7_precedence_and_generic_fallback() {
        let temp = TempDir::new("bitstream-variants");
        let root = temp.path();

        // Direct open-source output takes precedence when enabled (iCE40 .bin and Artix-7 .bit).
        let board_bin = board_bitstream_path(root, Board::Cu);
        fs::write(&board_bin, "oss").unwrap();
        let cu_prepared = fixture_prepared(root, Board::Cu);
        assert_eq!(
            find_bitstream(&cu_prepared, &board_bin, true),
            Some(board_bin.clone())
        );

        let au_oss_dir = root.join("au-oss");
        fs::create_dir_all(&au_oss_dir).unwrap();
        let au_oss_bit = board_bitstream_path(&au_oss_dir, Board::Au);
        fs::write(&au_oss_bit, "oss-bit").unwrap();
        let au_oss_prepared = fixture_prepared(&au_oss_dir, Board::Au);
        assert_eq!(
            find_bitstream(&au_oss_prepared, &au_oss_bit, true),
            Some(au_oss_bit)
        );

        // Artix-7 prefers alchitry.bit over alchitry.bin.
        let au_dir = root.join("au");
        fs::create_dir_all(&au_dir).unwrap();
        let au_board_bit = board_bitstream_path(&au_dir, Board::Au);
        let au_prepared = fixture_prepared(&au_dir, Board::Au);
        let bin = au_dir.join("alchitry.bin");
        fs::write(&bin, "bin").unwrap();
        assert_eq!(
            find_bitstream(&au_prepared, &au_board_bit, false),
            Some(bin)
        );
        let bit = au_dir.join("alchitry.bit");
        fs::write(&bit, "bit").unwrap();
        assert_eq!(
            find_bitstream(&au_prepared, &au_board_bit, false),
            Some(bit)
        );

        // Generic fallback finds nested .bit/.bin while skipping board_bitstream_destination.
        let fallback_dir = root.join("fallback");
        let nested = fallback_dir.join("sub");
        fs::create_dir_all(&nested).unwrap();
        let fallback_dest = board_bitstream_path(&fallback_dir, Board::Cu);
        fs::write(&fallback_dest, "stale").unwrap();
        let other = nested.join("custom.bin");
        fs::write(&other, "fresh").unwrap();
        let fallback_prepared = fixture_prepared(&fallback_dir, Board::Cu);
        assert_eq!(
            find_bitstream(&fallback_prepared, &fallback_dest, false),
            Some(other)
        );
    }

    #[test]
    fn find_timing_report_discovers_routed_timing_summary_and_variants() {
        let temp = TempDir::new("timing-rpt");
        let root = temp.path();
        let timing = root.join("timing_summary_routed.rpt");
        fs::write(&timing, "WNS(ns): 0.1 TNS(ns): 0.0").unwrap();
        assert_eq!(find_timing_report(root), Some(timing));

        let temp2 = TempDir::new("timing-prefixed");
        let prefixed = temp2.path().join("top_timing_summary_routed.rpt");
        fs::write(&prefixed, "WNS(ns): 0.2").unwrap();
        assert_eq!(find_timing_report(temp2.path()), Some(prefixed));

        let temp3 = TempDir::new("timing-srr");
        let srr = temp3.path().join("alchitry_imp/top.srr");
        fs::create_dir_all(srr.parent().unwrap()).unwrap();
        fs::write(&srr, "Worst slack in design: 1.5").unwrap();
        assert_eq!(find_timing_report(temp3.path()), Some(srr));
    }

    #[test]
    fn find_utilization_report_discovers_placer_log_and_prefers_utilization_routed() {
        let temp = TempDir::new("util-rpt");
        let root = temp.path();
        let placer = root.join("placer.log");
        fs::write(&placer, "Device Utilization Summary").unwrap();
        assert_eq!(find_utilization_report(root), Some(placer));

        let routed = root.join("utilization_routed.rpt");
        fs::write(&routed, "| Site Type | Used | Available |").unwrap();
        assert_eq!(find_utilization_report(root), Some(routed));
    }

    #[test]
    fn nextpnr_report_is_preferred_for_ice40_builds() {
        let temp = TempDir::new("ice40-nextpnr");
        let root = temp.path();
        fs::write(
            root.join("alchitry_nextpnr.json"),
            r#"{"fmax":[{"clk":"clk","constraint":100,"achieved":80}],"utilization":{"ICESTORM_LC":{"used":12,"available":7680}}}"#,
        )
        .unwrap();

        let reports = read_build_reports(root, Board::Cu, None);
        let timing = reports.timing.unwrap();
        assert!(!timing.constraints_met);
        assert!((timing.wns_ns.unwrap() + 2.5).abs() < 0.0001);
        assert_eq!(reports.utilization.unwrap().resources[0].name, "LC");
    }

    #[test]
    fn nextpnr_report_is_preferred_for_artix7_builds() {
        let temp = TempDir::new("artix7-nextpnr");
        let root = temp.path();
        fs::write(
            root.join("alchitry_nextpnr.json"),
            r#"{"fmax":{"clk":{"constraint":100,"achieved":125}},"utilization":{"SLICE_LUTX":{"used":40,"available":5200}}}"#,
        )
        .unwrap();
        fs::write(
            root.join("timing_summary_routed.rpt"),
            "WNS(ns): -9 TNS(ns): -9",
        )
        .unwrap();

        let reports = read_build_reports(root, Board::Au, None);
        let timing = reports.timing.unwrap();
        assert!(timing.constraints_met);
        assert_eq!(timing.wns_ns, Some(2.0));
        let utilization = reports.utilization.unwrap();
        let lut = utilization
            .resources
            .iter()
            .find(|resource| resource.name == "LUT")
            .unwrap();
        assert_eq!(lut.used, 40.0);
    }

    #[test]
    fn read_build_reports_falls_back_to_vivado_and_icecube_reports_and_captured_output() {
        // Vivado fallback reads timing & utilization files and does NOT fall back to captured_output.
        let vivado_dir = TempDir::new("vivado-fallback");
        fs::write(
            vivado_dir.path().join("timing_summary_routed.rpt"),
            "WNS(ns): 1.25 TNS(ns): 0.0",
        )
        .unwrap();
        let icecube_log = "Final Design Statistics\nNumber of LUTs: 10\nLogicCells: 32\nDevice Utilization Summary\nLogicCells: 10/32 (31%)\n";
        let vivado_reports = read_build_reports(vivado_dir.path(), Board::Au, Some(icecube_log));
        assert_eq!(vivado_reports.timing.unwrap().wns_ns, Some(1.25));
        assert!(vivado_reports.utilization.is_none());

        fs::write(
            vivado_dir.path().join("utilization_routed.rpt"),
            "| Site Type | Used | Available | Util% |\n| Slice LUTs | 55 | 20800 | 0.26 |\n",
        )
        .unwrap();
        let vivado_full = read_build_reports(vivado_dir.path(), Board::Au, None);
        assert_eq!(vivado_full.utilization.unwrap().resources[0].used, 55.0);

        // iCEcube2 fallback parses .srr timing and falls back to captured_output for utilization.
        let icecube_dir = TempDir::new("icecube-fallback");
        fs::write(
            icecube_dir.path().join("top.srr"),
            "Worst slack in design: 3.5\n",
        )
        .unwrap();
        let icecube_reports = read_build_reports(icecube_dir.path(), Board::Cu, Some(icecube_log));
        assert_eq!(icecube_reports.timing.unwrap().wns_ns, Some(3.5));
        let util = icecube_reports.utilization.unwrap();
        assert!(
            util.resources
                .iter()
                .any(|r| r.name == "LUT" && r.used == 10.0)
        );
    }

    #[test]
    fn vivado_backend_removes_stale_open_source_bitstreams_reports_and_build_meta() {
        let temp = TempDir::new("vivado-clean");
        let root = temp.path();
        let meta = build_meta_path(root, Board::Au);
        for path in [
            root.join("alchitry_nextpnr.json"),
            root.join("alchitry.bit"),
            root.join("alchitry.bin"),
            root.join("alchitry_au.bit"),
            root.join("alchitry_au.bin"),
            meta.clone(),
        ] {
            fs::write(path, "stale").unwrap();
        }

        remove_stale_open_source_outputs(root, Board::Au).unwrap();

        assert!(!root.join("alchitry_nextpnr.json").exists());
        assert!(!root.join("alchitry.bit").exists());
        assert!(!root.join("alchitry.bin").exists());
        assert!(!root.join("alchitry_au.bit").exists());
        assert!(!root.join("alchitry_au.bin").exists());
        assert!(!meta.exists());
    }

    #[cfg(unix)]
    #[test]
    fn run_prepared_reports_tool_failed_and_missing_tool_with_vivado_stub() {
        use std::{os::unix::fs::PermissionsExt, sync::atomic::AtomicBool};

        use crate::{Artix7Backend, BuildConfig, BuildError, run_prepared};

        let temp = TempDir::new("run-prepared");
        let root = temp.path();

        // Failing stub script -> ToolFailed
        let failing_stub = root.join("fake_vivado.sh");
        fs::write(&failing_stub, "#!/bin/sh\necho 'vivado fail'\nexit 2\n").unwrap();
        fs::set_permissions(&failing_stub, fs::Permissions::from_mode(0o755)).unwrap();

        let config = BuildConfig {
            vivado_path: Some(failing_stub),
            artix7_backend: Artix7Backend::Vivado,
            ..BuildConfig::default()
        };
        let mut lines = Vec::new();
        let err = run_prepared(
            fixture_prepared(root, Board::Au),
            &config,
            &AtomicBool::new(false),
            |line| lines.push(line.to_owned()),
        )
        .unwrap_err();
        assert!(matches!(err, BuildError::ToolFailed { ref tool, .. } if tool == "Vivado"));
        assert!(lines.iter().any(|l| l == "vivado fail"));

        // Missing executable path -> MissingTool
        let missing_config = BuildConfig {
            vivado_path: Some(root.join("does-not-exist")),
            artix7_backend: Artix7Backend::Vivado,
            ..BuildConfig::default()
        };
        let missing_err = run_prepared(
            fixture_prepared(root, Board::Au),
            &missing_config,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(missing_err, BuildError::MissingTool { .. }));

        // Succeeding Vivado stub emitting alchitry.bit copies it to alchitry_au.bit and writes build_meta.
        let ok_dir = TempDir::new("run-prepared-ok");
        let ok_root = ok_dir.path();
        let ok_stub = ok_root.join("ok_vivado.sh");
        fs::write(&ok_stub, "#!/bin/sh\nprintf 'bitdata' > alchitry.bit\n").unwrap();
        fs::set_permissions(&ok_stub, fs::Permissions::from_mode(0o755)).unwrap();
        let ok_config = BuildConfig {
            vivado_path: Some(ok_stub),
            artix7_backend: Artix7Backend::Vivado,
            ..BuildConfig::default()
        };
        let result = run_prepared(
            fixture_prepared(ok_root, Board::Au),
            &ok_config,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        let expected_bit = board_bitstream_path(ok_root, Board::Au);
        assert_eq!(result.bitstream, Some(expected_bit.clone()));
        assert_eq!(fs::read(&expected_bit).unwrap(), b"bitdata");
        assert!(build_meta_path(ok_root, Board::Au).is_file());
    }

    #[test]
    fn icecube_post_route_sbtimer_report_is_preferred_over_srr() {
        use crate::TimingReportStage;

        let temp = TempDir::new("icecube-sbtimer-priority");
        let root = temp.path();
        let router_dir = root.join("alchitry_imp/sbt/outputs/router");
        fs::create_dir_all(&router_dir).unwrap();
        // Pre-P&R Synplify report claims passing +2.0 ns.
        fs::write(
            root.join("alchitry_imp/top.srr"),
            "Worst slack in design: 2.0\n",
        )
        .unwrap();
        // Post-route sbtimer report shows failing -1.25 ns.
        fs::write(
            router_dir.join("top_timing.rpt"),
            "Clock: clk\nRequested Frequency: 100.0 MHz\nAchieved Frequency: 88.9 MHz\nWorst slack: -1.25 ns\n",
        )
        .unwrap();

        let reports = read_build_reports(root, Board::Cu, None);
        let timing = reports.timing.expect("expected timing summary");
        assert_eq!(timing.report_stage, TimingReportStage::PostRoute);
        assert!(!timing.constraints_met);
        assert!((timing.wns_ns.unwrap() + 1.25).abs() < 0.001);
    }

    #[test]
    fn vivado_post_route_phys_opt_meta_sets_marginal_warning_and_checkpoint_path() {
        use crate::TimingStatus;

        let temp = TempDir::new("vivado-phys-opt-meta");
        let root = temp.path();
        fs::write(
            root.join("timing_summary_routed.rpt"),
            "WNS(ns): 0.14 TNS(ns): 0.0 WHS(ns): 0.05 THS(ns): 0.0",
        )
        .unwrap();
        fs::write(
            root.join("alchitry_timing_meta.json"),
            r#"{"post_route_phys_opt_ran":true,"pre_wns_ns":-0.32,"pre_whs_ns":0.06,"post_wns_ns":0.14,"post_whs_ns":0.05,"closed_timing":true}"#,
        )
        .unwrap();
        let dcp = root.join("routed.dcp");
        fs::write(&dcp, "dummy-dcp").unwrap();

        let reports = read_build_reports(root, Board::Au, None);
        let timing = reports.timing.expect("expected timing summary");
        assert!(timing.constraints_met);
        assert_eq!(timing.status, TimingStatus::MetWithWarning);
        assert!(
            timing.marginal_warning.as_deref().is_some_and(|w| w
                .contains("post-route physical optimization")
                && w.contains("-0.32"))
        );
        assert_eq!(timing.checkpoint_path.as_deref(), Some(dcp.as_path()));
    }
}
