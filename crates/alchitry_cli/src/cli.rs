use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fs,
    io::{Error as IoError, ErrorKind},
    path::{Path, PathBuf},
};

use alchitry_boards::Board;
use alchitry_library::ComponentLibrary;
use alchitry_project::{FileRole, ProjectInfo, Workspace};
use alchitry_python::TyChecker;

pub(crate) const MAIN_USAGE: &str = "usage: alchitry lsp | alchitry mcp [--project <file.alp | dir>] [--components <dir>]... [--allow-hardware] | alchitry parse <file> [--tokens] | alchitry check <paths...> [--top <module>] [--board <board>] [--components <dir>]... [--extern <stub>]... [--format short|rich] [--no-lint] | alchitry project <file.alp> [--components <dir>]... | alchitry translate <file.alp> [--out dir] [--components <dir>]... | alchitry build <file.alp> [--components <dir>]... [--vivado dir] [--icecube dir] [--icecube-license file] [--oss] [--jobs n] [--strategy default|high-effort] [--save-dcp] [--seed n] [--fail-on-timing] | alchitry timing <file.alp> [--paths n] [--failing-only] [--json] | alchitry load <file.bit | file.bin | project.alp> [--board <board>] [--index <n>] [--ram | --flash] [--backend d2xx|libusb] | alchitry erase [--board <board>] [--index <n>] [--backend d2xx|libusb] | alchitry boards [--backend d2xx|libusb] | alchitry sim <project.alp | paths...> [TESTS...] [-k <pattern>] [--simulator icarus|verilator] [--trace fst|vcd|none] [--out <dir>] [--jobs N] [--report <file.json>] | alchitry toolchain status|install|update|use|remove|ty|git";

pub(crate) const SIM_USAGE: &str = "usage: alchitry sim <project.alp | paths...> [TESTS...] [-k <pattern>] [--simulator icarus|verilator] [--trace fst|vcd|none] [--out <dir>] [--jobs N] [--report <file.json>]";

pub(crate) const TOOLCHAIN_USAGE: &str = "usage: alchitry toolchain status [--json]\n       alchitry toolchain install [--release <date>|latest] [--profile sim,ice40,artix7] [--force]\n       alchitry toolchain update [--check]\n       alchitry toolchain use <id>\n       alchitry toolchain remove <id>\n       alchitry toolchain ty <status|install>\n       alchitry toolchain git <status|install>";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputFormat {
    Short,
    Rich,
}

pub(crate) fn usage_error() -> IoError {
    IoError::new(ErrorKind::InvalidInput, MAIN_USAGE)
}

pub(crate) fn sim_usage_error() -> IoError {
    IoError::new(ErrorKind::InvalidInput, SIM_USAGE)
}

pub(crate) fn toolchain_usage_error() -> IoError {
    IoError::new(ErrorKind::InvalidInput, TOOLCHAIN_USAGE)
}

pub(crate) fn next_arg_value<'a, T>(
    args: &'a [T],
    index: &mut usize,
    make_error: fn() -> IoError,
) -> Result<&'a T, IoError> {
    *index += 1;
    args.get(*index).ok_or_else(make_error)
}

pub(crate) fn next_arg_str<'a>(
    args: &'a [OsString],
    index: &mut usize,
    make_error: fn() -> IoError,
) -> Result<&'a str, IoError> {
    next_arg_value(args, index, make_error)?
        .to_str()
        .ok_or_else(make_error)
}

pub(crate) fn next_arg_lossy(
    args: &[OsString],
    index: &mut usize,
    make_error: fn() -> IoError,
) -> Result<String, IoError> {
    Ok(next_arg_value(args, index, make_error)?
        .to_string_lossy()
        .into_owned())
}

pub(crate) fn next_arg_path(
    args: &[OsString],
    index: &mut usize,
    make_error: fn() -> IoError,
) -> Result<PathBuf, IoError> {
    Ok(PathBuf::from(next_arg_value(args, index, make_error)?))
}

pub(crate) fn parse_board(name: &str) -> Result<Board, IoError> {
    Board::from_name(name)
        .ok_or_else(|| IoError::new(ErrorKind::InvalidInput, format!("unknown board: {name}")))
}

pub(crate) fn parse_output_format(value: &str) -> Result<OutputFormat, IoError> {
    match value {
        "short" => Ok(OutputFormat::Short),
        "rich" => Ok(OutputFormat::Rich),
        _ => Err(usage_error()),
    }
}

pub(crate) fn parse_jobs(value: &str, zero_message: &str) -> Result<usize, IoError> {
    let jobs = value.parse::<usize>().map_err(|_| {
        IoError::new(
            ErrorKind::InvalidInput,
            format!("invalid --jobs value '{value}'"),
        )
    })?;
    if jobs == 0 {
        return Err(IoError::new(ErrorKind::InvalidInput, zero_message));
    }
    Ok(jobs)
}

pub(crate) fn require_alp_path(path: &Path, message: &str) -> Result<(), IoError> {
    if !has_extension(path, "alp") {
        return Err(IoError::new(ErrorKind::InvalidInput, message));
    }
    Ok(())
}

pub(crate) fn load_project_workspace(
    workspace: &mut Workspace,
    project_path: &Path,
    component_library: &ComponentLibrary,
) -> Result<ProjectInfo, Box<dyn Error>> {
    let text = fs::read_to_string(project_path)?;
    let info = workspace.load_project(project_path, text, component_library);
    if let Some(checker) = TyChecker::from_environment() {
        workspace.set_python_checker(checker);
    }
    Ok(info)
}

pub(crate) fn apply_workspace_overrides(
    workspace: &mut Workspace,
    board: Option<Board>,
    top: Option<String>,
) {
    if let Some(board) = board {
        workspace.set_board(Some(board));
    }
    if let Some(top) = top {
        workspace.set_top(Some(top));
    }
}

pub(crate) fn upsert_files_from_paths(
    workspace: &mut Workspace,
    paths: &[PathBuf],
    role: FileRole,
) -> Result<(), Box<dyn Error>> {
    for path in paths {
        let text = fs::read_to_string(path)?;
        workspace.upsert_file(path, text, role)?;
    }
    Ok(())
}

pub(crate) fn collect_source_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let mut files = Vec::new();
    for path in paths {
        collect_source_path(path, &mut files)?;
    }
    files.sort();
    files.dedup();
    Ok(files)
}

pub(crate) fn find_project_file(paths: &[PathBuf]) -> Result<Option<PathBuf>, Box<dyn Error>> {
    let mut projects = Vec::new();
    for path in paths {
        if path.is_file() && has_extension(path, "alp") {
            projects.push(path.clone());
        } else if path.is_dir() {
            collect_project_paths(path, &mut projects)?;
        }
    }
    projects.sort();
    projects.dedup();
    match projects.as_slice() {
        [] => Ok(None),
        [path] => Ok(Some(path.clone())),
        _ => Err(IoError::new(
            ErrorKind::InvalidInput,
            format!(
                "multiple .alp projects found; pass one project file explicitly: {}",
                projects
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
        .into()),
    }
}

fn collect_project_paths(path: &Path, projects: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    let mut entries = fs::read_dir(path)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort();
    for entry in entries {
        if entry.is_dir() {
            let name = entry
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or_default();
            if name.starts_with('.') || matches!(name, "target" | "node_modules") {
                continue;
            }
            collect_project_paths(&entry, projects)?;
        } else if has_extension(&entry, "alp") {
            projects.push(entry);
        }
    }
    Ok(())
}

fn collect_source_path(path: &Path, files: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    if path.is_dir() {
        let mut entries = fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        entries.sort();
        for entry in entries {
            let name = entry
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or_default();
            if name.starts_with('.') || matches!(name, "target" | "node_modules") {
                continue;
            }
            collect_source_path(&entry, files)?;
        }
    } else if is_supported_source(path) {
        files.push(path.to_path_buf());
    } else {
        return Err(IoError::new(
            ErrorKind::InvalidInput,
            format!("expected a source file or directory: {}", path.display()),
        )
        .into());
    }
    Ok(())
}

fn is_supported_source(path: &Path) -> bool {
    ["luc", "sv", "v", "svh", "vh", "acf", "xdc", "pcf", "sdc"]
        .iter()
        .any(|extension| has_extension(path, extension))
}

pub(crate) fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|actual| actual.eq_ignore_ascii_case(extension))
}

pub(crate) fn canonical_or_clone(path: &Path) -> PathBuf {
    alchitry_toolchain::canonicalize_path(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, path::PathBuf};

    use alchitry_boards::Board;
    use alchitry_build::{Artix7Backend, Ice40Backend};
    use alchitry_sim::{Simulator, Trace};
    use alchitry_toolchain::{Profile, default_profiles_for_host};

    use super::{
        OutputFormat, next_arg_str, next_arg_value, parse_board, parse_jobs, parse_output_format,
        sim_usage_error, toolchain_usage_error, usage_error,
    };
    use crate::commands::{
        build::{parse_build_args, parse_translate_args},
        check::{parse_check_args, parse_parse_args},
        load::{parse_boards_args, parse_erase_args, parse_load_args},
        project::parse_project_args,
        sim::parse_sim_args,
        toolchain::{parse_install_args, parse_status_flag, parse_update_flag},
    };

    fn os_args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    fn string_args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn next_arg_value_advances_index_and_errors_when_missing() {
        let args = os_args(&["--top", "my_top"]);
        let mut index = 0;
        let value = next_arg_value(&args, &mut index, usage_error).unwrap();
        assert_eq!(value, "my_top");
        assert_eq!(index, 1);

        let err = next_arg_value(&args, &mut index, usage_error).unwrap_err();
        assert!(err.to_string().starts_with("usage: alchitry "));
        assert_eq!(index, 2);

        let str_args = string_args(&["--release", "2026-12-08"]);
        let mut str_index = 0;
        assert_eq!(
            next_arg_value(&str_args, &mut str_index, toolchain_usage_error).unwrap(),
            "2026-12-08"
        );
        let err = next_arg_value(&str_args, &mut str_index, toolchain_usage_error).unwrap_err();
        assert!(err.to_string().contains("usage: alchitry toolchain"));
    }

    #[test]
    fn next_arg_str_reads_and_errors_when_missing() {
        let args = os_args(&["--format", "rich"]);
        let mut index = 0;
        assert_eq!(
            next_arg_str(&args, &mut index, usage_error).unwrap(),
            "rich"
        );
        assert_eq!(index, 1);

        let err = next_arg_str(&args, &mut index, sim_usage_error).unwrap_err();
        assert!(err.to_string().starts_with("usage: alchitry sim "));
    }

    #[test]
    fn parse_output_format_validates_values() {
        assert_eq!(parse_output_format("rich").unwrap(), OutputFormat::Rich);
        assert_eq!(parse_output_format("short").unwrap(), OutputFormat::Short);
        assert!(parse_output_format("json").is_err());
        assert!(parse_output_format("").is_err());
    }

    #[test]
    fn parse_board_resolves_names_and_rejects_unknown() {
        assert_eq!(parse_board("Alchitry Au").unwrap(), Board::Au);
        assert_eq!(parse_board("Cu").unwrap(), Board::Cu);
        assert_eq!(parse_board("AuV2-35T").unwrap(), Board::AuV2T35);
        assert!(parse_board("nonexistent").is_err());
    }

    #[test]
    fn parse_jobs_rejects_zero_and_non_numeric() {
        assert_eq!(parse_jobs("4", "--jobs must be positive").unwrap(), 4);
        let zero_err = parse_jobs("0", "--jobs must be positive").unwrap_err();
        assert!(zero_err.to_string().contains("--jobs must be positive"));
        let nan_err = parse_jobs("nope", "--jobs must be positive").unwrap_err();
        assert!(nan_err.to_string().contains("invalid --jobs value 'nope'"));
    }

    #[test]
    fn parse_command_flags() {
        let parsed = parse_parse_args(&os_args(&["src/top.luc", "--tokens"])).unwrap();
        assert_eq!(parsed.file, PathBuf::from("src/top.luc"));
        assert!(parsed.show_tokens);

        let without_tokens = parse_parse_args(&os_args(&["src/top.luc"])).unwrap();
        assert!(!without_tokens.show_tokens);

        assert!(parse_parse_args(&[]).is_err());
        assert!(parse_parse_args(&os_args(&["src/top.luc", "--bogus"])).is_err());
    }

    #[test]
    fn check_command_flags() {
        let parsed = parse_check_args(&os_args(&[
            "src/top.luc",
            "--top",
            "top",
            "--board",
            "Alchitry Au",
            "--components",
            "lib",
            "--extern",
            "ext.sv",
            "--format",
            "rich",
            "--no-lint",
        ]))
        .unwrap();
        assert_eq!(parsed.input_paths, vec![PathBuf::from("src/top.luc")]);
        assert_eq!(parsed.top.as_deref(), Some("top"));
        assert_eq!(parsed.board, Some(Board::Au));
        assert_eq!(parsed.component_paths, vec![PathBuf::from("lib")]);
        assert_eq!(parsed.extern_paths, vec![PathBuf::from("ext.sv")]);
        assert_eq!(parsed.format, OutputFormat::Rich);
        assert!(!parsed.lint);

        assert!(parse_check_args(&os_args(&["--no-lint"])).is_err());
        assert!(parse_check_args(&os_args(&["src/top.luc", "--top"])).is_err());
        assert!(parse_check_args(&os_args(&["src/top.luc", "--bogus"])).is_err());
    }

    #[test]
    fn project_command_flags() {
        let project =
            parse_project_args(&os_args(&["proj.alp", "--components", "comp_a"])).unwrap();
        assert_eq!(project.path, PathBuf::from("proj.alp"));
        assert_eq!(project.component_paths, vec![PathBuf::from("comp_a")]);
        assert!(parse_project_args(&os_args(&["proj.txt"])).is_err());
        assert!(parse_project_args(&os_args(&["proj.alp", "--components"])).is_err());
    }

    #[test]
    fn translate_command_flags() {
        let translate = parse_translate_args(&os_args(&[
            "proj.alp",
            "--out",
            "out_dir",
            "--components",
            "comp_a",
            "--components",
            "comp_b",
        ]))
        .unwrap();
        assert_eq!(translate.path, PathBuf::from("proj.alp"));
        assert_eq!(translate.output_directory, Some(PathBuf::from("out_dir")));
        assert_eq!(
            translate.component_paths,
            vec![PathBuf::from("comp_a"), PathBuf::from("comp_b")]
        );
        assert!(parse_translate_args(&os_args(&["proj.alp", "--components"])).is_err());
        assert!(parse_translate_args(&os_args(&["proj.alp", "--bogus"])).is_err());
        assert!(parse_translate_args(&os_args(&["proj.luc"])).is_err());
    }

    #[test]
    fn build_command_flags() {
        let build = parse_build_args(&os_args(&[
            "proj.alp",
            "--components",
            "comp_a",
            "--components",
            "comp_b",
            "--vivado",
            "/opt/vivado",
            "--icecube",
            "/opt/icecube",
            "--icecube-license",
            "/opt/license.dat",
            "--jobs",
            "6",
            "--oss",
        ]))
        .unwrap();
        assert_eq!(build.path, PathBuf::from("proj.alp"));
        assert_eq!(
            build.component_paths,
            vec![PathBuf::from("comp_a"), PathBuf::from("comp_b")]
        );
        assert_eq!(build.config.vivado_path, Some(PathBuf::from("/opt/vivado")));
        assert_eq!(
            build.config.icecube_path,
            Some(PathBuf::from("/opt/icecube"))
        );
        assert_eq!(
            build.config.icecube_license,
            Some(PathBuf::from("/opt/license.dat"))
        );
        assert_eq!(build.config.jobs, 6);
        assert_eq!(build.config.ice40_backend, Ice40Backend::OpenSource);
        assert_eq!(build.config.artix7_backend, Artix7Backend::OpenSource);

        assert!(parse_build_args(&os_args(&["proj.alp", "--components"])).is_err());
        assert!(parse_build_args(&os_args(&["proj.alp", "--jobs", "0"])).is_err());
        assert!(parse_build_args(&os_args(&["proj.luc"])).is_err());
        assert!(parse_build_args(&os_args(&["proj.alp", "--tclsh", "/usr/bin/tclsh"])).is_err());
    }

    #[test]
    fn sim_command_flags() {
        let parsed = parse_sim_args(&os_args(&[
            "proj.alp",
            "tests/test_a.py",
            "-k",
            "counter",
            "--simulator",
            "verilator",
            "--trace",
            "vcd",
            "--out",
            "sim_out",
            "-j",
            "3",
            "--report",
            "report.json",
            "--top",
            "top_mod",
            "--board",
            "Cu",
            "--components",
            "lib",
        ]))
        .unwrap();
        assert_eq!(
            parsed.positional,
            vec![PathBuf::from("proj.alp"), PathBuf::from("tests/test_a.py")]
        );
        assert_eq!(parsed.filter.as_deref(), Some("counter"));
        assert_eq!(parsed.simulator, Some(Simulator::Verilator));
        assert_eq!(parsed.trace, Trace::Vcd);
        assert_eq!(parsed.out_dir, Some(PathBuf::from("sim_out")));
        assert_eq!(parsed.jobs, 3);
        assert_eq!(parsed.report_path, Some(PathBuf::from("report.json")));
        assert_eq!(parsed.top.as_deref(), Some("top_mod"));
        assert_eq!(parsed.board, Some(Board::Cu));
        assert_eq!(parsed.component_paths, vec![PathBuf::from("lib")]);

        assert!(parse_sim_args(&[]).is_err());
        assert!(parse_sim_args(&os_args(&["proj.alp", "--jobs", "0"])).is_err());
        assert!(parse_sim_args(&os_args(&["proj.alp", "--trace", "bogus"])).is_err());
        assert!(parse_sim_args(&os_args(&["proj.alp", "--unknown"])).is_err());
    }

    #[test]
    fn toolchain_install_flags() {
        let defaults = parse_install_args(&[]).unwrap();
        assert_eq!(defaults.release, None);
        assert_eq!(defaults.profiles, default_profiles_for_host().unwrap());
        assert!(!defaults.force);

        let custom = parse_install_args(&string_args(&[
            "--release",
            "2026-12-08",
            "--profile",
            "sim",
            "--force",
        ]))
        .unwrap();
        assert_eq!(custom.release.as_deref(), Some("2026-12-08"));
        assert_eq!(custom.profiles, vec![Profile::Sim]);
        assert!(custom.force);

        let artix7 = parse_install_args(&string_args(&["--profile", "sim,artix7"])).unwrap();
        assert_eq!(artix7.profiles, vec![Profile::Sim, Profile::Artix7]);

        assert!(parse_install_args(&string_args(&["--release"])).is_err());
        assert!(parse_install_args(&string_args(&["--profile", "unknown"])).is_err());
        assert!(parse_install_args(&string_args(&["--bogus"])).is_err());
    }

    #[test]
    fn toolchain_status_flags() {
        assert!(!parse_status_flag(&[]).unwrap());
        assert!(parse_status_flag(&string_args(&["--json"])).unwrap());
        assert!(parse_status_flag(&string_args(&["--bogus"])).is_err());
    }

    #[test]
    fn toolchain_update_flags() {
        assert!(!parse_update_flag(&[]).unwrap());
        assert!(parse_update_flag(&string_args(&["--check"])).unwrap());
        assert!(parse_update_flag(&string_args(&["--bogus"])).is_err());
    }

    #[test]
    fn load_command_flags() {
        use alchitry_interface::UsbBackend;

        let load = parse_load_args(&os_args(&[
            "project.alp",
            "--board",
            "AuV2-35T",
            "--index",
            "1",
            "--ram",
            "--backend",
            "libusb",
        ]))
        .unwrap();
        assert_eq!(load.target, PathBuf::from("project.alp"));
        assert_eq!(load.board, Some(Board::AuV2T35));
        assert_eq!(load.index, 1);
        assert!(!load.flash);
        assert_eq!(load.backend, Some(UsbBackend::LibUsb));

        let default_flash = parse_load_args(&os_args(&["alchitry_au.bin"])).unwrap();
        assert!(default_flash.flash);
        assert_eq!(default_flash.index, 0);
        assert_eq!(default_flash.board, None);

        assert!(parse_load_args(&os_args(&["a.bin", "--ram", "--flash"])).is_err());
        assert!(parse_load_args(&[]).is_err());
    }

    #[test]
    fn erase_command_flags() {
        use alchitry_interface::UsbBackend;

        let erase = parse_erase_args(&os_args(&[
            "--board",
            "Cu",
            "--index",
            "2",
            "--backend",
            "d2xx",
        ]))
        .unwrap();
        assert_eq!(erase.board, Some(Board::Cu));
        assert_eq!(erase.index, 2);
        assert_eq!(erase.backend, Some(UsbBackend::D2xx));
        assert!(parse_erase_args(&os_args(&["unexpected"])).is_err());
    }

    #[test]
    fn boards_command_flags() {
        use alchitry_interface::UsbBackend;

        let boards = parse_boards_args(&os_args(&["--backend", "libusb"])).unwrap();
        assert_eq!(boards.backend, Some(UsbBackend::LibUsb));
        assert!(parse_boards_args(&os_args(&["--bogus"])).is_err());
    }
}
