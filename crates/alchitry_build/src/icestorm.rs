use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::atomic::AtomicBool,
};

use alchitry_boards::Board;
use alchitry_project::SOURCE_DIR;
use alchitry_toolchain::{Profile, Tool, Toolchain, process, require};

use crate::{BuildError, PreparedBuild, board_bitstream_path, freshness::build_meta_path};

const NEXT_PNR_REPORT: &str = "alchitry_nextpnr.json";

pub(crate) fn build(
    prepared: &PreparedBuild,
    config: &crate::BuildConfig,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    let toolchain = Toolchain::locate().map_err(|missing| BuildError::MissingTool {
        tool: "Alchitry open source toolchain".to_owned(),
        detail: format!(
            "{}. Install an Open Source Toolchain in Settings > External Tools.",
            missing.hint
        ),
    })?;
    require(&toolchain, Profile::Ice40).map_err(|error| BuildError::MissingTool {
        tool: "Alchitry open source toolchain".to_owned(),
        detail: format!("{error}. Install the Ice40 profile in Settings > External Tools."),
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
    remove_stale_icecube_reports(&prepared.directory)?;

    let json = prepared.directory.join("alchitry.json");
    let asc = prepared.directory.join("alchitry.asc");
    let report = prepared.directory.join(NEXT_PNR_REPORT);
    let timing_report = prepared.directory.join(crate::TIMING_REPORT_FILE);
    let pcf = prepared.directory.join("alchitry_nextpnr.pcf");
    let bitstream = board_bitstream_path(&prepared.directory, prepared.board);
    let build_meta = build_meta_path(&prepared.directory, prepared.board);
    for path in [
        &json,
        &asc,
        &report,
        &timing_report,
        &pcf,
        &bitstream,
        &build_meta,
    ] {
        remove_if_exists(path)?;
    }

    let pcf_text = merged_pcf(&prepared.constraint_directory)?;
    fs::write(&pcf, pcf_text)?;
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

    output("Starting Yosys (slang)...");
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

    output("Starting nextpnr-ice40...");
    let mut nextpnr_arguments = nextpnr_args(prepared.board, &json, &pcf, &asc, &report)?;
    if let Some(seed) = config.nextpnr_seed {
        nextpnr_arguments.push("--seed".to_owned());
        nextpnr_arguments.push(seed.to_string());
    }
    let mut nextpnr = toolchain.command(Tool::NextpnrIce40);
    nextpnr
        .args(nextpnr_arguments)
        .current_dir(&prepared.directory);
    let status = run_tool(
        &mut nextpnr,
        "nextpnr-ice40",
        &toolchain.path(Tool::NextpnrIce40),
        cancelled,
        output,
    )?;
    ensure_success(status, "nextpnr-ice40")?;

    output("Starting icepack...");
    let mut icepack = toolchain.command(Tool::Icepack);
    icepack
        .arg(&asc)
        .arg(&bitstream)
        .current_dir(&prepared.directory);
    let status = run_tool(
        &mut icepack,
        "icepack",
        &toolchain.path(Tool::Icepack),
        cancelled,
        output,
    )?;
    ensure_success(status, "icepack")?;
    Ok(status)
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
                    "Could not start {tool} at `{}`: {io_error}. Check the Open Source Toolchain installation in Settings.",
                    executable.display()
                ),
            }
        }
        other => BuildError::from(other),
    })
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

fn remove_stale_icecube_reports(directory: &Path) -> Result<(), std::io::Error> {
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
    let mut script = format!("read_slang -top {top} -I {SOURCE_DIR}");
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
        let rel = format!(
            "{SOURCE_DIR}/{}",
            input.file_name().unwrap_or_default().to_string_lossy()
        );
        script.push(' ');
        script.push_str(&yosys_arg(&rel));
    }
    script.push_str("\nsynth_ice40 -top ");
    script.push_str(top);
    script.push_str(" -json alchitry.json\n");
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

fn nextpnr_args(
    board: Board,
    json: &Path,
    pcf: &Path,
    asc: &Path,
    report: &Path,
) -> Result<Vec<String>, BuildError> {
    let device = board.ice_device().ok_or_else(|| BuildError::MissingTool {
        tool: "nextpnr-ice40 device".to_owned(),
        detail: format!("Board {} does not specify an iCE40 device.", board.name()),
    })?;
    let package = board.ice_package().ok_or_else(|| BuildError::MissingTool {
        tool: "nextpnr-ice40 package".to_owned(),
        detail: format!("Board {} does not specify an iCE40 package.", board.name()),
    })?;
    let device = device
        .strip_prefix("iCE40")
        .unwrap_or(device)
        .to_ascii_lowercase();
    Ok(vec![
        format!("--{device}"),
        "--package".to_owned(),
        package.to_ascii_lowercase(),
        "--json".to_owned(),
        json.to_string_lossy().into_owned(),
        "--pcf".to_owned(),
        pcf.to_string_lossy().into_owned(),
        "--asc".to_owned(),
        asc.to_string_lossy().into_owned(),
        "--report".to_owned(),
        report.to_string_lossy().into_owned(),
        "--opt-timing".to_owned(),
        "--timing-allow-fail".to_owned(),
    ])
}

fn merged_pcf(directory: &Path) -> Result<String, std::io::Error> {
    let mut pcf_files = Vec::new();
    let mut sdc_files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        match path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("pcf") => pcf_files.push(path),
            Some("sdc") => sdc_files.push(path),
            _ => {}
        }
    }
    pcf_files.sort();
    sdc_files.sort();

    let mut merged = String::new();
    for path in pcf_files {
        append_lines(&mut merged, &fs::read_to_string(path)?);
    }
    for path in sdc_files {
        for (port, frequency_mhz) in parse_clock_constraints(&fs::read_to_string(path)?) {
            merged.push_str(&format!("set_frequency {port} {frequency_mhz:.6}\n"));
        }
    }
    Ok(merged)
}

fn append_lines(output: &mut String, text: &str) {
    output.push_str(text);
    if !text.is_empty() && !text.ends_with('\n') {
        output.push('\n');
    }
}

fn parse_clock_constraints(text: &str) -> Vec<(String, f64)> {
    alchitry_constraints::parse_native_clock_constraints(text)
        .into_iter()
        .filter(|clock| clock.target_kind == alchitry_constraints::NativeClockTargetKind::Port)
        .map(|clock| (clock.port, 1000.0 / clock.period_ns))
        .collect()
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
        merged_pcf, nextpnr_args, parse_clock_constraints, remove_stale_icecube_reports,
        source_files, yosys_arg, yosys_script,
    };
    use crate::BuildError;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-icestorm-{label}-{}-{id}",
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

    #[test]
    fn merges_generated_and_native_pcf_and_converts_sdc_periods() {
        let temp = TempDir::new("pcf");
        let root = temp.path();
        fs::write(root.join("alchitry.pcf"), "set_io clk A1\n").unwrap();
        fs::write(root.join("extra.pcf"), "set_io led B2").unwrap();
        fs::write(
            root.join("alchitry.sdc"),
            "create_clock -name {clk} -period 10.000 [get_ports {clk}]\n",
        )
        .unwrap();

        let merged = merged_pcf(root).unwrap();
        assert!(merged.contains("set_io clk A1\n"));
        assert!(merged.contains("set_io led B2\n"));
        assert!(merged.contains("set_frequency clk 100.000000\n"));
    }

    #[test]
    fn parses_clock_constraints_edge_cases_and_ignores_invalid_entries() {
        let sdc = "\
# create_clock -period 10 [get_ports commented]
create_clock -period 5.0 [get_ports {clk}];
create_clock -period 20 [get_ports \"data_clk\"]
create_clock -period 25 \\
    [get_ports aux_clk]
create_clock -period 10 [get_ports {clk_a clk_b}]
create_clock -period 10 [get_pins u_pll/clk_out]
create_clock -period 10 [get_nets internal_clk]
create_generated_clock -divide_by 2 -source [get_ports clk] [get_pins u_div/q]
create_clock -period 0 [get_ports zero]
create_clock -period -5 [get_ports neg]
create_clock -period NaN [get_ports nan_clk]
create_clock -period inf [get_ports inf_clk]
create_clock -period 10 [get_ports {}]
create_clock -period 10 [get_ports unclosed
";
        assert_eq!(
            parse_clock_constraints(sdc),
            [
                ("clk".to_owned(), 200.0),
                ("data_clk".to_owned(), 50.0),
                ("aux_clk".to_owned(), 40.0),
                ("clk_a".to_owned(), 100.0),
                ("clk_b".to_owned(), 100.0),
            ]
        );
    }

    #[test]
    fn generates_slang_script_escaping_spaces_and_backslashes() {
        assert_eq!(yosys_arg(r"a\b c.sv"), r#""a\\b c.sv""#);
        let script = yosys_script(
            "alchitry_top",
            &[
                PathBuf::from("build/source/a.sv"),
                PathBuf::from(r"build/source/my mod.sv"),
            ],
            Path::new("build"),
            &[
                PathBuf::from("build/source"),
                PathBuf::from("build/source/inc"),
                PathBuf::from("build/source/my inc"),
            ],
            &[
                ("USE_FAST".to_owned(), "1".to_owned()),
                ("INIT_VAL".to_owned(), "8'h5A".to_owned()),
                ("MSG".to_owned(), "a;b".to_owned()),
            ],
        );
        assert!(
            script.contains(
                "read_slang -top alchitry_top -I source -I source/inc -I \"source/my inc\" -D USE_FAST=1 -D \"INIT_VAL=8'h5A\" -D \"MSG=a;b\""
            ),
            "{script}"
        );
        assert!(script.contains("source/a.sv"));
        assert!(script.contains("\"source/my mod.sv\""));
        assert!(script.contains("synth_ice40 -top alchitry_top -json alchitry.json"));
    }

    #[test]
    fn derives_supported_nextpnr_arguments_and_rejects_non_ice40_boards() {
        let args = nextpnr_args(
            Board::Cu,
            Path::new("alchitry.json"),
            Path::new("alchitry_nextpnr.pcf"),
            Path::new("alchitry.asc"),
            Path::new("alchitry_nextpnr.json"),
        )
        .unwrap();
        assert_eq!(args[0], "--hx8k");
        assert_eq!(args[1..3], ["--package", "cb132"]);
        assert!(args.contains(&"--opt-timing".to_owned()));
        assert!(args.contains(&"--timing-allow-fail".to_owned()));

        assert!(matches!(
            nextpnr_args(
                Board::Au,
                Path::new("a.json"),
                Path::new("a.pcf"),
                Path::new("a.asc"),
                Path::new("r.json"),
            ),
            Err(BuildError::MissingTool { .. })
        ));
    }

    #[test]
    fn source_files_filters_verilog_extensions_and_sorts() {
        let temp = TempDir::new("sources");
        for name in ["z.sv", "a.v", "B.SV", "ignored.luc", "notes.txt"] {
            fs::write(temp.path().join(name), "").unwrap();
        }
        let files: Vec<_> = source_files(temp.path())
            .unwrap()
            .into_iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files, vec!["B.SV", "a.v", "z.sv"]);
    }

    #[test]
    fn remove_stale_icecube_reports_cleans_nested_reports_and_keeps_other_files() {
        let temp = TempDir::new("stale-reports");
        let nested = temp.path().join("alchitry_imp/sbt/outputs");
        fs::create_dir_all(&nested).unwrap();
        let stale = [
            temp.path().join("timing_summary_routed.rpt"),
            nested.join("top_timing_summary_routed.rpt"),
            nested.join("alchitry_top_timing.rpt"),
            nested.join("top.srr"),
            nested.join("utilization_routed.rpt"),
            nested.join("placer.log"),
        ];
        for path in &stale {
            fs::write(path, "old").unwrap();
        }
        let keep = nested.join("keep.txt");
        fs::write(&keep, "keep").unwrap();

        remove_stale_icecube_reports(temp.path()).unwrap();

        for path in &stale {
            assert!(!path.exists(), "should have removed {}", path.display());
        }
        assert!(keep.is_file());
    }
}
