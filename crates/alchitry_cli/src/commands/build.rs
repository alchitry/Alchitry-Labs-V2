use std::{
    error::Error,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use alchitry_build::{
    Artix7Backend, BuildConfig, BuildTimingStrategy, Ice40Backend, TimingSummary,
    build as build_project, read_build_reports, read_timing_history,
};
use alchitry_library::ComponentLibrary;
use alchitry_project::{SOURCE_DIR, Workspace};

use super::{has_error_diagnostics, print_project_diagnostics};
use crate::cli::{
    load_project_workspace, next_arg_path, next_arg_str, parse_jobs, require_alp_path, usage_error,
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TranslateArgs {
    pub(crate) path: PathBuf,
    pub(crate) output_directory: Option<PathBuf>,
    pub(crate) component_paths: Vec<PathBuf>,
}

pub(crate) struct BuildArgs {
    pub(crate) path: PathBuf,
    pub(crate) config: BuildConfig,
    pub(crate) component_paths: Vec<PathBuf>,
    pub(crate) fail_on_timing: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TimingArgs {
    pub(crate) path: PathBuf,
    pub(crate) max_paths: usize,
    pub(crate) failing_only: bool,
    pub(crate) json: bool,
}

pub(crate) fn parse_translate_args(args: &[OsString]) -> Result<TranslateArgs, Box<dyn Error>> {
    let path = PathBuf::from(args.first().ok_or_else(usage_error)?);
    let mut output_directory = None;
    let mut component_paths = Vec::new();
    let mut index = 1;
    while index < args.len() {
        match args[index].to_str() {
            Some("--out") => {
                output_directory = Some(next_arg_path(args, &mut index, usage_error)?);
            }
            Some("--components") => {
                component_paths.push(next_arg_path(args, &mut index, usage_error)?);
            }
            _ => {
                return Err(usage_error().into());
            }
        }
        index += 1;
    }
    require_alp_path(&path, "translate expects a .alp project file")?;
    Ok(TranslateArgs {
        path,
        output_directory,
        component_paths,
    })
}

pub(crate) fn parse_build_args(args: &[OsString]) -> Result<BuildArgs, Box<dyn Error>> {
    let path = PathBuf::from(args.first().ok_or_else(usage_error)?);
    require_alp_path(&path, "build expects a .alp project file")?;
    let mut config = BuildConfig::default();
    let mut component_paths = Vec::new();
    let mut fail_on_timing = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].to_str() {
            Some("--components") => {
                component_paths.push(next_arg_path(args, &mut index, usage_error)?);
            }
            Some("--vivado") => {
                config.vivado_path = Some(next_arg_path(args, &mut index, usage_error)?);
            }
            Some("--icecube") => {
                config.icecube_path = Some(next_arg_path(args, &mut index, usage_error)?);
            }
            Some("--icecube-license") => {
                config.icecube_license = Some(next_arg_path(args, &mut index, usage_error)?);
            }
            Some("--oss") => {
                config.ice40_backend = Ice40Backend::OpenSource;
                config.artix7_backend = Artix7Backend::OpenSource;
            }
            Some("--jobs") => {
                let value = next_arg_str(args, &mut index, usage_error)?;
                config.jobs = parse_jobs(value, "--jobs must be positive")?;
            }
            Some("--strategy") => {
                let value = next_arg_str(args, &mut index, usage_error)?;
                config.timing_strategy = match value {
                    "default" => BuildTimingStrategy::Default,
                    "high-effort" | "high_effort" => BuildTimingStrategy::HighEffort,
                    _ => return Err(usage_error().into()),
                };
            }
            Some("--save-dcp") => {
                config.always_save_vivado_checkpoint = true;
            }
            Some("--seed") => {
                let value = next_arg_str(args, &mut index, usage_error)?;
                let seed = value.parse::<u64>().map_err(|_| usage_error())?;
                config.nextpnr_seed = Some(seed);
            }
            Some("--fail-on-timing") => {
                fail_on_timing = true;
            }
            _ => return Err(usage_error().into()),
        }
        index += 1;
    }
    Ok(BuildArgs {
        path,
        config,
        component_paths,
        fail_on_timing,
    })
}

pub(crate) fn parse_timing_args(args: &[OsString]) -> Result<TimingArgs, Box<dyn Error>> {
    let path = PathBuf::from(args.first().ok_or_else(usage_error)?);
    require_alp_path(&path, "timing expects a .alp project file")?;
    let mut max_paths = 10usize;
    let mut failing_only = false;
    let mut json = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].to_str() {
            Some("--paths") => {
                let value = next_arg_str(args, &mut index, usage_error)?;
                max_paths = value.parse::<usize>().map_err(|_| usage_error())?.max(1);
            }
            Some("--failing-only") => {
                failing_only = true;
            }
            Some("--json") => {
                json = true;
            }
            _ => return Err(usage_error().into()),
        }
        index += 1;
    }
    Ok(TimingArgs {
        path,
        max_paths,
        failing_only,
        json,
    })
}

pub(crate) fn run_translate(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_translate_args(args)?;
    let mut workspace = Workspace::new();
    let library = ComponentLibrary::new(parsed.component_paths);
    load_project_workspace(&mut workspace, &parsed.path, &library)?;
    let diagnostics = workspace.diagnostics();
    print_project_diagnostics(&workspace, &diagnostics);
    if has_error_diagnostics(&diagnostics) {
        return Ok(1);
    }
    let translation = workspace.translate();
    print_project_diagnostics(&workspace, &translation.diagnostics);
    if has_error_diagnostics(&translation.diagnostics) {
        return Ok(1);
    }
    let directory = parsed.output_directory.unwrap_or_else(|| {
        parsed
            .path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("build")
            .join(SOURCE_DIR)
    });
    fs::create_dir_all(&directory)?;
    for file in &translation.files {
        fs::write(directory.join(&file.name), &file.text)?;
        println!("{}", directory.join(&file.name).display());
    }
    fs::write(
        directory.join("name_map.json"),
        translation.name_map_json()?,
    )?;
    Ok(0)
}

pub(crate) fn run_build(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_build_args(args)?;
    let mut workspace = Workspace::new();
    let library = ComponentLibrary::new(parsed.component_paths);
    load_project_workspace(&mut workspace, &parsed.path, &library)?;
    let directory = parsed
        .path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("build");
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_flag = cancelled.clone();
    let _ = ctrlc::set_handler(move || {
        cancel_flag.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let result = match build_project(
        &mut workspace,
        &directory,
        &parsed.config,
        &cancelled,
        |line| println!("{line}"),
    ) {
        Ok(result) => result,
        Err(error @ alchitry_build::BuildError::Diagnostics(_))
        | Err(error @ alchitry_build::BuildError::Translation(_)) => {
            if let alchitry_build::BuildError::Diagnostics(diagnostics)
            | alchitry_build::BuildError::Translation(diagnostics) = &error
            {
                print_project_diagnostics(&workspace, diagnostics);
            }
            eprintln!("{error}");
            return Ok(1);
        }
        Err(error) => return Err(error.into()),
    };
    println!("Build completed: {}", result.prepared.directory.display());
    if let Some(bitstream) = result.bitstream {
        println!("Bitstream: {}", bitstream.display());
    }
    let mut timing_failed = false;
    if let Some(timing) = result.timing {
        timing_failed = timing.is_failed();
        print_timing_summary(&timing, 5, false);
    }
    if parsed.fail_on_timing && timing_failed {
        return Ok(1);
    }
    Ok(0)
}

pub(crate) fn run_timing(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_timing_args(args)?;
    let mut workspace = Workspace::new();
    load_project_workspace(&mut workspace, &parsed.path, &ComponentLibrary::default())?;
    let board = workspace
        .project_info()
        .and_then(|info| info.board)
        .ok_or("project does not specify a board")?;
    let directory = parsed
        .path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("build");
    let reports = read_build_reports(&directory, board, None);
    let Some(timing) = reports.timing else {
        eprintln!("No timing report found in `{}`.", directory.display());
        return Ok(1);
    };
    if parsed.json {
        let history = read_timing_history(&directory);
        let payload = serde_json::json!({
            "timing": timing,
            "history": history,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        print_timing_summary(&timing, parsed.max_paths, parsed.failing_only);
    }
    Ok(i32::from(timing.is_failed()))
}

fn print_timing_summary(timing: &TimingSummary, max_paths: usize, failing_only: bool) {
    println!("Timing constraints met: {}", timing.constraints_met);
    println!(
        "Timing stage: {} ({})",
        timing.report_stage.label(),
        timing.toolchain.label()
    );
    if let Some(warning) = &timing.marginal_warning {
        println!("WARNING: {warning}");
    }
    if let Some(wns) = timing.wns_ns {
        println!("Worst negative slack: {wns:.3} ns");
    }
    if let Some(tns) = timing.tns_ns {
        println!("Total negative slack: {tns:.3} ns");
    }
    if let Some(whs) = timing.whs_ns() {
        println!("Worst hold slack: {whs:.3} ns");
    }
    if let Some(wpws) = timing.wpws_ns() {
        println!("Worst pulse width slack: {wpws:.3} ns");
    }
    if let Some(fmax) = timing.estimated_fmax_mhz() {
        println!("Estimated Fmax: {fmax:.1} MHz");
    }
    let failing = timing.total_failing_endpoints();
    if failing > 0 {
        println!("Failing endpoints: {failing}");
    }
    if !timing.clocks.is_empty() {
        println!("Clocks:");
        for clk in &timing.clocks {
            let fmax = clk
                .estimated_fmax_mhz()
                .map(|f| format!("{f:.1} MHz"))
                .unwrap_or_else(|| "—".to_owned());
            let wns = clk
                .wns_ns
                .map(|w| format!("{w:+.3} ns"))
                .unwrap_or_else(|| "—".to_owned());
            println!("  {} · WNS {wns} · Fmax {fmax}", clk.name);
        }
    }
    let filtered: Vec<_> = timing
        .paths
        .iter()
        .filter(|p| !failing_only || p.is_failing())
        .take(max_paths)
        .collect();
    if !filtered.is_empty() {
        println!("Top paths ({}):", filtered.len());
        for path in filtered {
            let slack = path
                .slack_ns
                .map(|s| format!("{s:+.3} ns"))
                .unwrap_or_else(|| "—".to_owned());
            let mut line = format!(
                "  #{} [{}] {slack}  {} -> {}",
                path.index,
                path.check_type.label(),
                path.display_source(),
                path.display_destination()
            );
            if let Some(delay) = path.data_path_delay_ns {
                line.push_str(&format!(" ({delay:.2} ns"));
                if let (Some(lp), Some(rp)) = (path.logic_percent(), path.route_percent()) {
                    line.push_str(&format!(", logic {lp:.0}% / route {rp:.0}%"));
                }
                line.push(')');
            }
            if !path.diagnoses.is_empty() {
                let badges = path
                    .diagnoses
                    .iter()
                    .map(|d| d.badge.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                line.push_str(&format!(" [{badges}]"));
            }
            println!("{line}");
        }
    }
    if let Some(dcp) = &timing.checkpoint_path {
        println!("Vivado checkpoint: {}", dcp.display());
    }
}
