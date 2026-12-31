use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::atomic::AtomicBool,
};

use alchitry_boards::Board;
use alchitry_project::SOURCE_DIR;
use alchitry_toolchain::{
    Platform, Profile, Tool, Toolchain, process, require, supported_profiles,
};

use crate::{
    BuildError, PreparedBuild, board_bin_path, board_bitstream_path, freshness::build_meta_path,
};

const NEXT_PNR_REPORT: &str = "alchitry_nextpnr.json";

pub(crate) fn build(
    prepared: &PreparedBuild,
    config: &crate::BuildConfig,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    let platform = Platform::host().map_err(|error| BuildError::MissingTool {
        tool: "Alchitry open source Artix-7 toolchain".to_owned(),
        detail: error.to_string(),
    })?;
    let supported = supported_profiles(platform).map_err(|error| BuildError::MissingTool {
        tool: "Alchitry open source Artix-7 toolchain".to_owned(),
        detail: error.to_string(),
    })?;
    if !supported.contains(&Profile::Artix7) {
        return Err(BuildError::MissingTool {
            tool: "Alchitry open source Artix-7 toolchain".to_owned(),
            detail: format!(
                "openXC7 does not provide an Artix-7 toolchain for {}.",
                platform.key()
            ),
        });
    }
    let toolchain = Toolchain::locate().map_err(|missing| BuildError::MissingTool {
        tool: "Alchitry open source toolchain".to_owned(),
        detail: format!(
            "{}. Install an Open Source Toolchain in Settings > External Tools.",
            missing.hint
        ),
    })?;
    require(&toolchain, Profile::Artix7).map_err(|error| BuildError::MissingTool {
        tool: "Alchitry open source toolchain".to_owned(),
        detail: format!("{error}. Install the Artix7 profile in Settings > External Tools."),
    })?;

    let inputs = source_files(&prepared.source_directory)?;
    if inputs.is_empty() {
        return Err(BuildError::MissingTool {
            tool: "SystemVerilog sources".to_owned(),
            detail: format!(
                "No Verilog or SystemVerilog sources were found in `{}`.",
                prepared.source_directory.display()
            ),
        });
    }
    remove_stale_vivado_reports(&prepared.directory)?;

    let json = prepared.directory.join("alchitry.json");
    let routed_json = prepared.directory.join("alchitry_routed.json");
    let report = prepared.directory.join(NEXT_PNR_REPORT);
    let timing_report = prepared.directory.join(crate::TIMING_REPORT_FILE);
    let xdc = prepared.directory.join("alchitry_nextpnr.xdc");
    let fasm = prepared.directory.join("alchitry.fasm");
    let frames = prepared.directory.join("alchitry.frames");
    let legacy_bit = prepared.directory.join("alchitry.bit");
    let legacy_bin = prepared.directory.join("alchitry.bin");
    let board_bitstream = board_bitstream_path(&prepared.directory, prepared.board);
    let board_bin = board_bin_path(&prepared.directory, prepared.board);
    let build_meta = build_meta_path(&prepared.directory, prepared.board);
    for path in [
        &json,
        &routed_json,
        &report,
        &timing_report,
        &xdc,
        &fasm,
        &frames,
        &legacy_bit,
        &legacy_bin,
        &board_bitstream,
        &board_bin,
        &build_meta,
    ] {
        remove_if_exists(path)?;
    }

    let xdc_text = merged_xdc(&prepared.constraint_directory)?;
    fs::write(&xdc, sanitize_xdc(&xdc_text))?;
    let script_path = prepared.directory.join("yosys.ys");
    fs::write(
        &script_path,
        yosys_script(
            &prepared.sv_top,
            &inputs,
            &prepared.directory,
            &prepared.include_dirs,
            &prepared.defines,
        ),
    )?;

    output("Starting Yosys (slang, Xilinx 7-series)...");
    let mut yosys = toolchain.command(Tool::Yosys);
    yosys
        .args(["-m", "slang", "-s"])
        .arg(&script_path)
        .current_dir(&prepared.directory);
    let status = run_tool(
        &mut yosys,
        "Yosys",
        &toolchain.path(Tool::Yosys),
        cancelled,
        output,
    )?;
    ensure_success(status, "Yosys")?;

    output("Starting nextpnr-xilinx...");
    let chipdb = chipdb_path(
        toolchain
            .openxc7_root()
            .ok_or_else(|| BuildError::MissingTool {
                tool: "Alchitry open source Artix-7 toolchain".to_owned(),
                detail: "openXC7 is not installed. Download openXC7 in Settings > External Tools."
                    .to_owned(),
            })?,
        prepared.board,
    );
    let mut nextpnr_arguments = nextpnr_args(
        prepared.board,
        &chipdb,
        &json,
        &routed_json,
        &xdc,
        &fasm,
        &report,
    );
    if let Some(seed) = config.nextpnr_seed {
        nextpnr_arguments.push("--seed".to_owned());
        nextpnr_arguments.push(seed.to_string());
    }
    let mut nextpnr = toolchain.command(Tool::NextpnrXilinx);
    nextpnr
        .args(nextpnr_arguments)
        .current_dir(&prepared.directory);
    let status = run_tool(
        &mut nextpnr,
        "nextpnr-xilinx",
        &toolchain.path(Tool::NextpnrXilinx),
        cancelled,
        output,
    )?;
    ensure_success(status, "nextpnr-xilinx")?;

    output("Starting fasm2frames...");
    let mut fasm2frames = toolchain.command(Tool::Fasm2Frames);
    fasm2frames
        .args(["--part", prepared.board.fpga_part(), "--db-root"])
        .arg(toolchain.prjxray_db_dir())
        .arg(&fasm)
        .current_dir(&prepared.directory);
    let status = run_tool_to_file(
        &mut fasm2frames,
        "fasm2frames",
        &toolchain.path(Tool::Fasm2Frames),
        &frames,
        cancelled,
        output,
    )?;
    ensure_success(status, "fasm2frames")?;

    output("Starting xc7frames2bit...");
    let part_file = toolchain
        .prjxray_db_dir()
        .join(prepared.board.fpga_part())
        .join("part.yaml");
    let mut frames2bit = toolchain.command(Tool::Xc7Frames2Bit);
    frames2bit
        .args(["--part_file"])
        .arg(part_file)
        .args(["--part_name", prepared.board.fpga_part(), "--frm_file"])
        .arg(&frames)
        .args(["--output_file"])
        .arg(&board_bitstream)
        .current_dir(&prepared.directory);
    let status = run_tool(
        &mut frames2bit,
        "xc7frames2bit",
        &toolchain.path(Tool::Xc7Frames2Bit),
        cancelled,
        output,
    )?;
    ensure_success(status, "xc7frames2bit")?;
    Ok(status)
}

fn run_tool(
    command: &mut Command,
    tool: &str,
    executable: &Path,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    process::run(command, cancelled, output)
        .map_err(|error| map_tool_error(error, tool, executable))
}

fn run_tool_to_file(
    command: &mut Command,
    tool: &str,
    executable: &Path,
    stdout_path: &Path,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    process::run_to_file(command, stdout_path, cancelled, output)
        .map_err(|error| map_tool_error(error, tool, executable))
}

fn map_tool_error(error: process::ProcessError, tool: &str, executable: &Path) -> BuildError {
    match error {
        process::ProcessError::Io(io_error) if io_error.kind() == std::io::ErrorKind::NotFound => {
            BuildError::MissingTool {
                tool: tool.to_owned(),
                detail: format!(
                    "Could not start {tool} at `{}`: {io_error}. Check the Open Source Toolchain installation in Settings.",
                    executable.display()
                ),
            }
        }
        other => BuildError::from(other),
    }
}

fn ensure_success(status: ExitStatus, tool: &str) -> Result<(), BuildError> {
    if status.success() {
        Ok(())
    } else {
        Err(BuildError::ToolFailed {
            tool: tool.to_owned(),
            status,
        })
    }
}

fn remove_if_exists(path: &Path) -> Result<(), std::io::Error> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn remove_stale_vivado_reports(directory: &Path) -> Result<(), std::io::Error> {
    let mut pending = vec![directory.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(current)? {
            let entry = entry?;
            let path = entry.path();
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                pending.push(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if name == "timing_summary_routed.rpt"
                || name.ends_with("_timing_summary_routed.rpt")
                || name.ends_with("_timing.rpt")
                || name.ends_with(".srr")
                || name == "utilization_routed.rpt"
                || name == "placer.log"
                || name == "timing_failing_paths.rpt"
                || name == "clock_interaction_routed.rpt"
                || name == "high_fanout_routed.rpt"
                || name == crate::VIVADO_TIMING_META_FILE
                || name == "routed.dcp"
            {
                fs::remove_file(path)?;
            }
        }
    }
    Ok(())
}

fn source_files(directory: &Path) -> Result<Vec<PathBuf>, std::io::Error> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("v") || extension.eq_ignore_ascii_case("sv")
            })
        {
            files.push(path);
        }
    }
    Ok(sv_adapter::order_sv_source_paths(&files))
}

fn yosys_script(
    top: &str,
    inputs: &[PathBuf],
    build_directory: &Path,
    include_dirs: &[PathBuf],
    defines: &[(String, String)],
) -> String {
    // Pass `--target xilinx` so `read_slang` loads Yosys's Xilinx 7-series
    // primitive libraries (`+/xilinx/cells_sim.v` and `+/xilinx/cells_xtra.v`)
    // directly into Slang's blackbox library with their parameter declarations
    // intact (e.g. `BSCANE2`'s `JTAG_CHAIN`). Pre-loading them via
    // `read_verilog -lib` imports parameterless RTLIL blackboxes into Slang
    // and rejects parameterized primitive instantiations.
    let mut script = format!("read_slang --target xilinx -top {top} -I {SOURCE_DIR}");
    let mut seen_includes = vec![SOURCE_DIR.to_owned()];
    for dir in include_dirs {
        let rel = dir.strip_prefix(build_directory).unwrap_or(dir);
        let formatted = rel.to_string_lossy().replace('\\', "/");
        if !formatted.is_empty() && !seen_includes.iter().any(|existing| existing == &formatted) {
            seen_includes.push(formatted.clone());
            script.push_str(" -I ");
            script.push_str(&yosys_arg(&formatted));
        }
    }
    for (key, value) in defines {
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = value.trim();
        script.push_str(" -D ");
        if value.is_empty() {
            script.push_str(&yosys_arg(key));
        } else {
            script.push_str(&yosys_arg(&format!("{key}={value}")));
        }
    }
    for input in inputs {
        script.push(' ');
        script.push_str(SOURCE_DIR);
        script.push('/');
        script.push_str(&yosys_escape(
            &input.file_name().unwrap_or_default().to_string_lossy(),
        ));
    }
    script.push_str("\nsynth_xilinx -top ");
    script.push_str(top);
    script.push_str(" -flatten -arch xc7\nwrite_json alchitry.json\n");
    script
}

fn yosys_arg(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|ch| if matches!(ch, '\r' | '\n') { ' ' } else { ch })
        .collect();
    let needs_quotes = sanitized.is_empty()
        || sanitized
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '\'' | '"' | ';' | '#' | '\\'));
    if !needs_quotes {
        return sanitized;
    }
    let mut out = String::with_capacity(sanitized.len() + 2);
    out.push('"');
    for ch in sanitized.chars() {
        match ch {
            '\\' | '"' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn yosys_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace(' ', "\\ ")
}

fn merged_xdc(directory: &Path) -> Result<String, std::io::Error> {
    let mut paths = fs::read_dir(directory)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            crate::cdc_constraints::vivado_ref_module_name(path).is_none()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| {
                        extension.eq_ignore_ascii_case("xdc")
                            || extension.eq_ignore_ascii_case("sdc")
                    })
        })
        .collect::<Vec<_>>();
    paths.sort();
    let mut merged = String::new();
    for path in paths {
        let text = fs::read_to_string(path)?;
        merged.push_str(&text);
        if !merged.ends_with('\n') {
            merged.push('\n');
        }
    }
    Ok(merged)
}

pub(crate) fn sanitize_xdc(text: &str) -> String {
    let mut output = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.contains("[current_design")
            || trimmed.starts_with("set_input_delay ")
            || trimmed.starts_with("set_output_delay ")
            || trimmed.starts_with("set_false_path")
            || trimmed.starts_with("set_max_delay")
            || trimmed.starts_with("set_multicycle_path ")
            || trimmed.starts_with("set_clock_groups")
            || trimmed.starts_with("set_property ASYNC_REG ")
            || trimmed.contains("[get_pins")
            || trimmed.contains("[get_cells")
        {
            continue;
        }
        let without_name = remove_option(trimmed, "-name");
        output.push_str(&unbrace_single_tokens(&without_name));
        output.push('\n');
    }
    output
}

fn remove_option(line: &str, option: &str) -> String {
    let mut result = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    let skip_ws = |mut pos: usize| {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        pos
    };
    let read_tcl_word = |start: usize| -> usize {
        let mut pos = start;
        let mut brace_depth = 0usize;
        let mut in_quotes = false;
        while pos < bytes.len() {
            let byte = bytes[pos];
            if byte == b'\\' && pos + 1 < bytes.len() {
                pos += 2;
                continue;
            }
            if !in_quotes && brace_depth == 0 && byte.is_ascii_whitespace() {
                break;
            }
            match byte {
                b'"' if brace_depth == 0 => {
                    in_quotes = !in_quotes;
                }
                b'{' if !in_quotes => {
                    brace_depth += 1;
                }
                b'}' if !in_quotes && brace_depth > 0 => {
                    brace_depth -= 1;
                }
                _ => {}
            }
            pos += 1;
        }
        pos
    };

    while i < bytes.len() {
        i = skip_ws(i);
        if i >= bytes.len() {
            break;
        }
        let end = read_tcl_word(i);
        let word = &line[i..end];
        i = end;
        if word == option {
            let arg_start = skip_ws(i);
            i = read_tcl_word(arg_start);
        } else {
            result.push(word);
        }
    }
    result.join(" ")
}

fn unbrace_single_tokens(line: &str) -> String {
    let mut result = String::with_capacity(line.len());
    let mut start = 0;
    while let Some(open_relative) = line[start..].find('{') {
        let open = start + open_relative;
        result.push_str(&line[start..open]);
        let Some(close_relative) = line[open + 1..].find('}') else {
            result.push_str(&line[open..]);
            return result;
        };
        let close = open + 1 + close_relative;
        let inner = &line[open + 1..close];
        if !inner.is_empty() && !inner.chars().any(char::is_whitespace) && !inner.contains('{') {
            result.push_str(inner);
        } else {
            result.push('{');
            start = open + 1;
            continue;
        }
        start = close + 1;
    }
    result.push_str(&line[start..]);
    result
}

fn chipdb_path(openxc7_root: &Path, board: Board) -> PathBuf {
    let part = board.fpga_part();
    let chip = if part.starts_with("xc7a35t") || part.starts_with("xc7a50t") {
        "xc7a50t"
    } else if part.starts_with("xc7a100t") {
        "xc7a100t"
    } else {
        "xc7a200t"
    };
    openxc7_root
        .join("share/nextpnr/himbaechel/xilinx")
        .join(format!("chipdb-{chip}.bin"))
}

fn device_name(board: Board) -> &'static str {
    board.fpga_part()
}

fn nextpnr_args(
    board: Board,
    chipdb: &Path,
    json: &Path,
    routed_json: &Path,
    xdc: &Path,
    fasm: &Path,
    report: &Path,
) -> Vec<String> {
    vec![
        "--chipdb".to_owned(),
        chipdb.to_string_lossy().into_owned(),
        "--device".to_owned(),
        device_name(board).to_owned(),
        "--json".to_owned(),
        json.to_string_lossy().into_owned(),
        "--write".to_owned(),
        routed_json.to_string_lossy().into_owned(),
        "--report".to_owned(),
        report.to_string_lossy().into_owned(),
        "--opt-timing".to_owned(),
        "--timing-allow-fail".to_owned(),
        "-o".to_owned(),
        format!("xdc={}", xdc.display()),
        "-o".to_owned(),
        format!("fasm={}", fasm.display()),
    ]
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use alchitry_boards::Board;

    use super::{
        chipdb_path, merged_xdc, nextpnr_args, remove_stale_vivado_reports, sanitize_xdc,
        source_files, unbrace_single_tokens, yosys_script,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("alchitry-xray-{label}-{}-{id}", std::process::id()));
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

    #[test]
    fn xdc_sanitizer_removes_comments_blank_lines_vivado_syntax_and_unbraces_tokens() {
        let sanitized = sanitize_xdc(
            "\n# a comment\n  \n[current_design]\ncreate_clock -period 10 -name sys_clk [get_ports {clk}]\nset_property PACKAGE_PIN {M16} [get_ports {clk}]\nset_property -dict { PACKAGE_PIN L14 IOSTANDARD LVCMOS33 } [get_ports led]\nset_property RAW {unclosed\n",
        );
        assert!(!sanitized.contains("# a comment"));
        assert!(!sanitized.contains("current_design"));
        assert!(!sanitized.contains("-name"));
        assert!(sanitized.contains("[get_ports clk]"));
        assert!(sanitized.contains("PACKAGE_PIN M16"));
        assert!(sanitized.contains("-dict { PACKAGE_PIN L14 IOSTANDARD LVCMOS33 }"));
        assert!(sanitized.contains("RAW {unclosed"));
    }

    #[test]
    fn yosys_script_synthesizes_xilinx_and_writes_json() {
        let script = yosys_script(
            "hello_top",
            &[
                PathBuf::from("top.sv"),
                PathBuf::from("module with space.sv"),
            ],
            Path::new("/build"),
            &[
                PathBuf::from("/build/source"),
                PathBuf::from("/build/source/inc"),
            ],
            &[
                ("TARGET_XC7".to_owned(), "1".to_owned()),
                ("INIT_VAL".to_owned(), "8'h5A".to_owned()),
            ],
        );
        assert!(script.starts_with(
            "read_slang --target xilinx -top hello_top -I source -I source/inc -D TARGET_XC7=1 -D \"INIT_VAL=8'h5A\" source/top.sv"
        ));
        assert!(script.contains("source/module\\ with\\ space.sv"));
        assert!(script.contains("synth_xilinx -top hello_top -flatten -arch xc7"));
        assert!(script.ends_with("write_json alchitry.json\n"));
    }

    #[test]
    fn nextpnr_uses_the_board_device_and_selects_chipdb_by_part_family() {
        let args = nextpnr_args(
            Board::Au,
            Path::new("chipdb.bin"),
            Path::new("netlist.json"),
            Path::new("routed.json"),
            Path::new("constraints.xdc"),
            Path::new("design.fasm"),
            Path::new("report.json"),
        );
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--device", "xc7a35tftg256-1"])
        );
        assert!(args.iter().any(|arg| arg == "xdc=constraints.xdc"));
        assert!(args.iter().any(|arg| arg == "fasm=design.fasm"));

        assert_eq!(
            chipdb_path(Path::new("openxc7"), Board::Au),
            PathBuf::from("openxc7/share/nextpnr/himbaechel/xilinx/chipdb-xc7a50t.bin")
        );
        assert_eq!(
            chipdb_path(Path::new("openxc7"), Board::AuV2T50)
                .file_name()
                .unwrap(),
            "chipdb-xc7a50t.bin"
        );
        assert_eq!(
            chipdb_path(Path::new("openxc7"), Board::PtV2T100)
                .file_name()
                .unwrap(),
            "chipdb-xc7a100t.bin"
        );
        assert_eq!(
            chipdb_path(Path::new("openxc7"), Board::PtV2T200)
                .file_name()
                .unwrap(),
            "chipdb-xc7a200t.bin"
        );
    }

    #[test]
    fn merged_xdc_concatenates_sorted_xdc_and_sdc_files_only() {
        let temp = TempDir::new("merged-xdc");
        fs::write(temp.path().join("b.xdc"), "line_b").unwrap();
        fs::write(temp.path().join("a.sdc"), "line_a").unwrap();
        fs::write(temp.path().join("ignored.pcf"), "set_io x 1\n").unwrap();

        let merged = merged_xdc(temp.path()).unwrap();
        assert_eq!(merged, "line_a\nline_b\n");
    }

    #[test]
    fn remove_stale_vivado_reports_cleans_nested_reports_only() {
        let temp = TempDir::new("stale-vivado");
        let nested = temp.path().join("sub");
        fs::create_dir_all(&nested).unwrap();
        let stale = [
            temp.path().join("timing_summary_routed.rpt"),
            temp.path().join("timing_failing_paths.rpt"),
            temp.path().join("clock_interaction_routed.rpt"),
            temp.path().join("high_fanout_routed.rpt"),
            temp.path().join("alchitry_timing_meta.json"),
            temp.path().join("routed.dcp"),
            nested.join("top_timing_summary_routed.rpt"),
            nested.join("top_timing.rpt"),
            nested.join("top.srr"),
            nested.join("utilization_routed.rpt"),
            nested.join("placer.log"),
        ];
        for path in &stale {
            fs::write(path, "stale").unwrap();
        }
        let keep = nested.join("keep.json");
        fs::write(&keep, "{}").unwrap();

        remove_stale_vivado_reports(temp.path()).unwrap();
        for path in &stale {
            assert!(!path.exists(), "expected removed: {}", path.display());
        }
        assert!(keep.is_file());
    }

    #[test]
    fn source_files_filters_verilog_extensions_and_sorts() {
        let temp = TempDir::new("xray-sources");
        for name in ["z.sv", "a.v", "B.SV", "ignored.luc", "readme.md"] {
            fs::write(temp.path().join(name), "").unwrap();
        }
        let names: Vec<_> = source_files(temp.path())
            .unwrap()
            .into_iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["B.SV", "a.v", "z.sv"]);
    }

    #[test]
    fn xdc_single_token_unbracing_preserves_dict_braces() {
        assert_eq!(
            unbrace_single_tokens("set_property -dict { PACKAGE_PIN {M16} } [get_ports {clk}]"),
            "set_property -dict { PACKAGE_PIN M16 } [get_ports clk]"
        );
    }

    #[test]
    fn sanitize_xdc_strips_vivado_only_timing_exceptions_and_async_reg() {
        let input = "\
set_property PACKAGE_PIN N14 [get_ports {clk}]
create_clock -period 10.000 -name clk_clk [get_ports {clk}]
set_input_delay -clock [get_clocks {clk_ft_clk}] -max 7.200 [get_ports {ft_data[0]}]
set_output_delay -clock [get_clocks {clk_ft_clk}] -min -4.500 [get_ports {ft_data[0]}]
set_false_path -from [get_ports {rst_n}]
set_max_delay -datapath_only -from [get_cells {a}] -to [get_cells {b}] 10.0
set_clock_groups -asynchronous -group [get_clocks {clk_clk}] -group [get_clocks {clk_ft_clk}]
set_property ASYNC_REG TRUE [get_cells -hier -filter {NAME =~ *D_rsync_q*}]
";
        let sanitized = sanitize_xdc(input);
        assert!(sanitized.contains("PACKAGE_PIN N14"));
        assert!(sanitized.contains("create_clock -period 10.000"));
        assert!(!sanitized.contains("set_input_delay"));
        assert!(!sanitized.contains("set_output_delay"));
        assert!(!sanitized.contains("set_false_path"));
        assert!(!sanitized.contains("set_max_delay"));
        assert!(!sanitized.contains("set_clock_groups"));
        assert!(!sanitized.contains("ASYNC_REG"));
    }
}
