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

use crate::{BuildError, PreparedBuild, board_bin_path, freshness::build_meta_path};

const NEXT_PNR_REPORT: &str = "alchitry_nextpnr.json";

pub(crate) fn build(
    prepared: &PreparedBuild,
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
            "{}. Install an Open Source Toolchain in Settings > Open Source Toolchain.",
            missing.hint
        ),
    })?;
    require(&toolchain, Profile::Artix7).map_err(|error| BuildError::MissingTool {
        tool: "Alchitry open source toolchain".to_owned(),
        detail: format!("{error}. Install the Artix7 profile in Settings > Open Source Toolchain."),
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
    let xdc = prepared.directory.join("alchitry_nextpnr.xdc");
    let fasm = prepared.directory.join("alchitry.fasm");
    let frames = prepared.directory.join("alchitry.frames");
    let bitstream = prepared.directory.join("alchitry.bit");
    let board_bin = board_bin_path(&prepared.directory, prepared.board);
    let build_meta = build_meta_path(&prepared.directory, prepared.board);
    for path in [
        &json,
        &routed_json,
        &report,
        &xdc,
        &fasm,
        &frames,
        &bitstream,
        &board_bin,
        &build_meta,
    ] {
        remove_if_exists(path)?;
    }

    let xdc_text = merged_xdc(&prepared.constraint_directory)?;
    fs::write(&xdc, sanitize_xdc(&xdc_text))?;
    let script_path = prepared.directory.join("yosys.ys");
    fs::write(&script_path, yosys_script(&prepared.sv_top, &inputs))?;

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
                detail: "openXC7 is not installed. Download openXC7 in Settings > Open Source Toolchain."
                    .to_owned(),
            })?,
        prepared.board,
    );
    let mut nextpnr = toolchain.command(Tool::NextpnrXilinx);
    nextpnr
        .args(nextpnr_args(
            prepared.board,
            &chipdb,
            &json,
            &routed_json,
            &xdc,
            &fasm,
            &report,
        ))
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
        .arg(&bitstream)
        .current_dir(&prepared.directory);
    let status = run_tool(
        &mut frames2bit,
        "xc7frames2bit",
        &toolchain.path(Tool::Xc7Frames2Bit),
        cancelled,
        output,
    )?;
    ensure_success(status, "xc7frames2bit")?;

    let bit_data = fs::read(&bitstream)?;
    fs::write(
        &board_bin,
        extract_bit_payload(&bit_data).map_err(|message| BuildError::MissingTool {
            tool: "xc7frames2bit output".to_owned(),
            detail: format!("Could not extract the raw FPGA bitstream: {message}"),
        })?,
    )?;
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
                || name.ends_with(".srr")
                || name == "utilization_routed.rpt"
                || name == "placer.log"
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
    files.sort();
    Ok(files)
}

fn yosys_script(top: &str, inputs: &[PathBuf]) -> String {
    let mut script = format!("read_slang -top {top} -I {SOURCE_DIR}");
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

fn yosys_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace(' ', "\\ ")
}

fn merged_xdc(directory: &Path) -> Result<String, std::io::Error> {
    let mut paths = fs::read_dir(directory)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    extension.eq_ignore_ascii_case("xdc") || extension.eq_ignore_ascii_case("sdc")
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
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.contains("[current_design") {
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
        "--timing-allow-fail".to_owned(),
        "-o".to_owned(),
        format!("xdc={}", xdc.display()),
        "-o".to_owned(),
        format!("fasm={}", fasm.display()),
    ]
}

fn extract_bit_payload(bitstream: &[u8]) -> Result<&[u8], &'static str> {
    let prefix_size = bitstream
        .get(..2)
        .map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]) as usize)
        .ok_or("truncated Xilinx bitstream header")?;
    let mut offset = 2usize
        .checked_add(prefix_size)
        .ok_or("invalid Xilinx bitstream header length")?;
    if offset > bitstream.len() {
        return Err("truncated Xilinx bitstream preamble");
    }
    loop {
        let tag =
            if offset == 2 + prefix_size && bitstream.get(offset..offset + 3) == Some(b"\0\x01a") {
                offset += 3;
                b'a'
            } else {
                let tag = *bitstream
                    .get(offset)
                    .ok_or("missing Xilinx bitstream payload tag")?;
                offset += 1;
                tag
            };
        if tag == b'e' {
            let length_bytes = bitstream
                .get(offset..offset + 4)
                .ok_or("truncated Xilinx bitstream payload length")?;
            let length = u32::from_be_bytes(length_bytes.try_into().unwrap()) as usize;
            offset += 4;
            let end = offset
                .checked_add(length)
                .ok_or("invalid Xilinx bitstream payload length")?;
            return bitstream
                .get(offset..end)
                .ok_or("truncated Xilinx bitstream payload");
        }
        if !matches!(tag, b'a'..=b'd') {
            return Err("invalid Xilinx bitstream header field");
        }
        let length_bytes = bitstream
            .get(offset..offset + 2)
            .ok_or("truncated Xilinx bitstream header field")?;
        let length = u16::from_be_bytes(length_bytes.try_into().unwrap()) as usize;
        offset += 2;
        offset = offset
            .checked_add(length)
            .ok_or("invalid Xilinx bitstream header field length")?;
        if offset > bitstream.len() {
            return Err("truncated Xilinx bitstream header field value");
        }
    }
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
        chipdb_path, extract_bit_payload, merged_xdc, nextpnr_args, remove_stale_vivado_reports,
        sanitize_xdc, source_files, unbrace_single_tokens, yosys_script,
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
        );
        assert!(script.contains("read_slang -top hello_top -I source source/top.sv"));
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
    fn extract_bit_payload_parses_multi_tlv_and_rejects_malformed_inputs() {
        let mut bitstream = vec![0, 9, 0x0f, 0xf0, 0x0f, 0xf0, 0x0f, 0xf0, 0x0f, 0xf0, 0x0f];
        bitstream.extend_from_slice(b"\0\x01a\0\x03top");
        bitstream.extend_from_slice(b"b\0\x04part");
        bitstream.extend_from_slice(b"c\0\x04date");
        bitstream.extend_from_slice(b"d\0\x04time");
        bitstream.extend_from_slice(b"e\0\0\0\x03\x11\x22\x33");
        assert_eq!(extract_bit_payload(&bitstream).unwrap(), [0x11, 0x22, 0x33]);

        // Truncated payload.
        assert!(extract_bit_payload(&bitstream[..bitstream.len() - 1]).is_err());
        // Fewer than 2 bytes.
        assert!(extract_bit_payload(&[]).is_err());
        assert!(extract_bit_payload(&[0]).is_err());
        // Truncated preamble.
        assert!(extract_bit_payload(&[0, 10, 1, 2]).is_err());
        // Bad tag.
        assert!(extract_bit_payload(&[0, 0, b'z', 0, 1, 0]).is_err());
        // Truncated TLV field length / value.
        assert!(extract_bit_payload(&[0, 0, b'a', 0]).is_err());
        assert!(extract_bit_payload(&[0, 0, b'a', 0, 5, 1, 2]).is_err());
        // Truncated payload length.
        assert!(extract_bit_payload(&[0, 0, b'e', 0, 0]).is_err());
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
            nested.join("top_timing_summary_routed.rpt"),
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
}
