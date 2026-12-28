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
    TimingSummary, UtilizationSummary,
    freshness::{build_meta_path, write_build_meta},
    icecube, icestorm, parse_icecube_timing, parse_icecube_utilization, parse_nextpnr_report,
    parse_vivado_timing, parse_vivado_utilization, tools, xray,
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
    if let Ok(text) = fs::read_to_string(directory.join("alchitry_nextpnr.json")) {
        let (timing, utilization) = parse_nextpnr_report(&text);
        if !timing.clocks.is_empty() || !utilization.resources.is_empty() {
            return BuildReports {
                timing: (!timing.clocks.is_empty()).then_some(timing),
                utilization: (!utilization.resources.is_empty()).then_some(utilization),
            };
        }
    }
    let (timing_path, utilization_path) = find_report_paths(directory);
    let timing = timing_path
        .and_then(|path| fs::read_to_string(path).ok())
        .map(|text| {
            if board.family() == FpgaFamily::Artix7 {
                parse_vivado_timing(&text)
            } else {
                parse_icecube_timing(&text)
            }
        });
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
    let status = if prepared.board.family() == FpgaFamily::Artix7 {
        if config.artix7_backend == Artix7Backend::OpenSource {
            xray::build(&prepared, cancelled, &mut capture_output)?
        } else {
            remove_stale_open_source_outputs(&prepared.directory, prepared.board)?;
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
        icestorm::build(&prepared, cancelled, &mut capture_output)?
    } else {
        remove_if_exists(&prepared.directory.join("alchitry_nextpnr.json"))?;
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
    let mut reports =
        read_build_reports(&prepared.directory, prepared.board, Some(&captured_output));
    if let Some(timing) = reports.timing.as_mut() {
        crate::resolve_timing_with_name_map(timing, &prepared.translation.name_map);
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
            write_build_meta(
                &prepared.directory,
                prepared.board,
                &board_bitstream_destination,
                prepared.started_at,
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

fn is_timing_report_name(name: &str) -> bool {
    name == "timing_summary_routed.rpt"
        || name.ends_with("_timing_summary_routed.rpt")
        || name.ends_with(".srr")
}

fn find_report_paths(directory: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let direct_timing = directory.join("timing_summary_routed.rpt");
    let mut timing = direct_timing.is_file().then_some(direct_timing);
    let direct_utilization = directory.join("utilization_routed.rpt");
    let mut utilization_routed = direct_utilization.is_file().then_some(direct_utilization);
    if timing.is_some() && utilization_routed.is_some() {
        return (timing, utilization_routed);
    }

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
                if timing.is_none() && is_timing_report_name(name) {
                    timing = Some(path.clone());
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
    (timing, utilization_routed.or(placer_log))
}

#[cfg(test)]
fn find_timing_report(directory: &Path) -> Option<PathBuf> {
    let direct = directory.join("timing_summary_routed.rpt");
    if direct.is_file() {
        return Some(direct);
    }
    find_file(directory, is_timing_report_name)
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
}
