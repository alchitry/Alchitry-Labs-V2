use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::atomic::AtomicBool,
};

use alchitry_boards::{Board, FpgaFamily};

use crate::{
    BuildConfig, BuildError, BuildResult, PreparedBuild, TimingSummary, UtilizationSummary,
    parse_icecube_timing, parse_icecube_utilization, parse_vivado_timing, parse_vivado_utilization,
    process, tools,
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
        let vivado = tools::resolve_vivado_executable(config.vivado_path.as_deref())?;
        let mut command = tools::vivado_command(&vivado, &prepared);
        run_tool(
            &mut command,
            "Vivado",
            &vivado,
            cancelled,
            &mut capture_output,
        )?
    } else {
        let icecube = tools::resolve_icecube_paths(config.icecube_path.as_deref())?;
        let license = tools::resolve_icecube_license(config.icecube_license.as_deref())?;
        let tclsh = tools::resolve_tclsh(&config.tclsh_path)?;

        let mut synthesis =
            tools::icecube_synthesis_command(&icecube, license.as_deref(), &prepared)?;
        let synthesis_status = run_tool(
            &mut synthesis,
            "iCEcube2 synthesis",
            &icecube.synpwrap,
            cancelled,
            &mut capture_output,
        )?;
        if !synthesis_status.success() {
            return Err(BuildError::ToolFailed {
                tool: "iCEcube2 synthesis".to_owned(),
                status: synthesis_status,
            });
        }
        let mut flow = tools::icecube_flow_command(&tclsh, &icecube, license.as_deref(), &prepared);
        run_tool(&mut flow, "tclsh", &tclsh, cancelled, &mut capture_output)?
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
    let bitstream = find_bitstream(&prepared, &board_bin_destination)
        .map(|bitstream| {
            if bitstream
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("bin"))
            {
                if bitstream != board_bin_destination {
                    fs::copy(&bitstream, &board_bin_destination)?;
                }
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
        BuildError::Io(io_error) if io_error.kind() == std::io::ErrorKind::NotFound => {
            BuildError::MissingTool {
                tool: tool.to_owned(),
                detail: format!(
                    "Could not start {tool} at `{}`: {io_error}",
                    executable.display()
                ),
            }
        }
        other => other,
    })
}

fn sanitized_board_name(board: Board) -> String {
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

fn find_bitstream(prepared: &PreparedBuild, board_bin_destination: &Path) -> Option<PathBuf> {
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

    use super::{board_bin_path, find_bitstream, find_timing_report, find_utilization_report};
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
            script: root.join("iCEcube2_flow.tcl"),
            translation: lucid_sv::Translation {
                files: Vec::new(),
                name_map: lucid_sv::NameMap::default(),
                diagnostics: Vec::new(),
            },
        };
        assert_eq!(find_bitstream(&prepared, &stale_copy), Some(fresh_bitmap));
        assert_eq!(find_timing_report(&root), Some(timing));
        assert_eq!(find_utilization_report(&root), Some(utilization));

        std::fs::remove_dir_all(root).unwrap();
    }
}
