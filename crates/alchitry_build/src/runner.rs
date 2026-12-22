use std::{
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
    let timing = find_timing_report(directory)
        .and_then(|path| fs::read_to_string(path).ok())
        .map(|text| {
            if board.family() == FpgaFamily::Artix7 {
                parse_vivado_timing(&text)
            } else {
                parse_icecube_timing(&text)
            }
        });
    let utilization_report = find_utilization_report(directory)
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
        remove_if_exists(&board_bin_path(&prepared.directory, prepared.board))?;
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
    let reports = read_build_reports(&prepared.directory, prepared.board, Some(&captured_output));
    let board_bin_destination = board_bin_path(&prepared.directory, prepared.board);
    let allow_direct_oss_output = match prepared.board.family() {
        FpgaFamily::Ice40 => config.ice40_backend == Ice40Backend::OpenSource,
        FpgaFamily::Artix7 => config.artix7_backend == Artix7Backend::OpenSource,
    };
    let bitstream = find_bitstream(&prepared, &board_bin_destination, allow_direct_oss_output)
        .map(|bitstream| {
            if bitstream
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("bin"))
            {
                if bitstream != board_bin_destination {
                    fs::copy(&bitstream, &board_bin_destination)?;
                }
                write_build_meta(
                    &prepared.directory,
                    prepared.board,
                    &board_bin_destination,
                    prepared.started_at,
                );
                Ok::<PathBuf, BuildError>(board_bin_destination)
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
        board_bin_path(directory, board),
        build_meta_path(directory, board),
    ] {
        remove_if_exists(&path)?;
    }
    Ok(())
}

fn find_timing_report(directory: &Path) -> Option<PathBuf> {
    find_file(directory, |name| {
        name == "timing_summary_routed.rpt"
            || name.ends_with("_timing_summary_routed.rpt")
            || name.ends_with(".srr")
    })
}

fn find_utilization_report(directory: &Path) -> Option<PathBuf> {
    find_file(directory, |name| name == "utilization_routed.rpt")
        .or_else(|| find_file(directory, |name| name == "placer.log"))
}

fn find_bitstream(
    prepared: &PreparedBuild,
    board_bin_destination: &Path,
    allow_direct_ice40_output: bool,
) -> Option<PathBuf> {
    if allow_direct_ice40_output && board_bin_destination.is_file() {
        return Some(board_bin_destination.to_path_buf());
    }
    if prepared.board.family() == FpgaFamily::Artix7 {
        for candidate in [
            prepared.directory.join("alchitry.bin"),
            prepared.directory.join("alchitry.bit"),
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
        path != board_bin_destination
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".bit") || name.ends_with(".bin"))
    })
}

fn find_file(directory: &Path, predicate: impl Fn(&str) -> bool) -> Option<PathBuf> {
    find_file_path(directory, |path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(&predicate)
    })
}

fn find_file_path(directory: &Path, predicate: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut pending = vec![directory.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let mut entries = fs::read_dir(directory)
            .ok()?
            .filter_map(Result::ok)
            .collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.path());
        for entry in entries {
            let path = entry.path();
            if entry.file_type().ok()?.is_dir() {
                pending.push(path);
            } else if predicate(&path) {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use alchitry_boards::Board;

    use super::{
        board_bin_path, find_bitstream, find_timing_report, find_utilization_report,
        read_build_reports, remove_stale_open_source_outputs,
    };
    use crate::PreparedBuild;

    #[test]
    fn board_bin_path_matches_the_build_output_name() {
        assert_eq!(
            board_bin_path(Path::new("/project/build"), Board::Cu),
            PathBuf::from("/project/build/alchitry_cu.bin")
        );
    }

    #[test]
    fn finds_timing_reports_and_prefers_fresh_icecube_bitmap_over_board_copy() {
        let root = std::env::temp_dir().join(format!("build-artifacts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bitmap_dir = root
            .join("alchitry_imp")
            .join("sbt")
            .join("outputs")
            .join("bitmap");
        std::fs::create_dir_all(&bitmap_dir).unwrap();
        let fresh_bitmap = bitmap_dir.join("alchitry_top_bitmap.bin");
        let stale_copy = root.join("alchitry_cu.bin");
        let timing = root.join("timing_summary_routed.rpt");
        let utilization = root.join("placer.log");
        std::fs::write(&fresh_bitmap, "new").unwrap();
        std::fs::write(&stale_copy, "old").unwrap();
        std::fs::write(&timing, "WNS(ns): 0.1 TNS(ns): 0.0").unwrap();
        std::fs::write(&utilization, "Device Utilization Summary").unwrap();

        let prepared = PreparedBuild {
            directory: root.clone(),
            source_directory: root.join("source"),
            constraint_directory: root.join("constraint"),
            board: Board::Cu,
            top: "alchitry_top".to_owned(),
            sv_top: "alchitry_top".to_owned(),
            script: root.join("alchitry_syn.prj"),
            translation: lucid_sv::Translation {
                files: Vec::new(),
                name_map: lucid_sv::NameMap::default(),
                diagnostics: Vec::new(),
            },
            started_at: std::time::SystemTime::UNIX_EPOCH,
        };
        assert_eq!(
            find_bitstream(&prepared, &stale_copy, false),
            Some(fresh_bitmap)
        );
        assert_eq!(find_timing_report(&root), Some(timing));
        assert_eq!(find_utilization_report(&root), Some(utilization));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nextpnr_report_is_preferred_for_ice40_builds() {
        let root = std::env::temp_dir().join(format!("build-nextpnr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("alchitry_nextpnr.json"),
            r#"{"fmax":[{"clk":"clk","constraint":100,"achieved":80}],"utilization":{"ICESTORM_LC":{"used":12,"available":7680}}}"#,
        )
        .unwrap();

        let reports = read_build_reports(&root, Board::Cu, None);
        let timing = reports.timing.unwrap();
        assert!(!timing.constraints_met);
        assert!((timing.wns_ns.unwrap() + 2.5).abs() < 0.0001);
        assert_eq!(reports.utilization.unwrap().resources[0].name, "LC");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nextpnr_report_is_preferred_for_artix7_builds() {
        let root =
            std::env::temp_dir().join(format!("build-artix7-nextpnr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("alchitry_nextpnr.json"),
            r#"{"fmax":{"clk":{"constraint":100,"achieved":125}},"utilization":{"SLICE_LUTX":{"used":40,"available":5200}}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("timing_summary_routed.rpt"),
            "WNS(ns): -9 TNS(ns): -9",
        )
        .unwrap();

        let reports = read_build_reports(&root, Board::Au, None);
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
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn vivado_backend_removes_stale_open_source_bitstreams_and_reports() {
        let root = std::env::temp_dir().join(format!("build-vivado-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for name in [
            "alchitry_nextpnr.json",
            "alchitry.bit",
            "alchitry.bin",
            "alchitry_au.bin",
        ] {
            std::fs::write(root.join(name), "stale").unwrap();
        }

        remove_stale_open_source_outputs(&root, Board::Au).unwrap();

        assert!(!root.join("alchitry_nextpnr.json").exists());
        assert!(!root.join("alchitry.bit").exists());
        assert!(!root.join("alchitry.bin").exists());
        assert!(!root.join("alchitry_au.bin").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
