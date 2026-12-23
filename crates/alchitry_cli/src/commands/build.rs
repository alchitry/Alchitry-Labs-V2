use std::{
    error::Error,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use alchitry_build::{Artix7Backend, BuildConfig, Ice40Backend, build as build_project};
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
}

pub(crate) struct BuildArgs {
    pub(crate) path: PathBuf,
    pub(crate) config: BuildConfig,
}

pub(crate) fn parse_translate_args(args: &[OsString]) -> Result<TranslateArgs, Box<dyn Error>> {
    let path = PathBuf::from(args.first().ok_or_else(usage_error)?);
    let mut output_directory = None;
    let mut index = 1;
    while index < args.len() {
        if args[index] == "--out" {
            output_directory = Some(next_arg_path(args, &mut index, usage_error)?);
        } else {
            return Err(usage_error().into());
        }
        index += 1;
    }
    require_alp_path(&path, "translate expects a .alp project file")?;
    Ok(TranslateArgs {
        path,
        output_directory,
    })
}

pub(crate) fn parse_build_args(args: &[OsString]) -> Result<BuildArgs, Box<dyn Error>> {
    let path = PathBuf::from(args.first().ok_or_else(usage_error)?);
    require_alp_path(&path, "build expects a .alp project file")?;
    let mut config = BuildConfig::default();
    let mut index = 1;
    while index < args.len() {
        match args[index].to_str() {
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
            _ => return Err(usage_error().into()),
        }
        index += 1;
    }
    Ok(BuildArgs { path, config })
}

pub(crate) fn run_translate(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_translate_args(args)?;
    let mut workspace = Workspace::new();
    load_project_workspace(&mut workspace, &parsed.path, &ComponentLibrary::default())?;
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
    load_project_workspace(&mut workspace, &parsed.path, &ComponentLibrary::default())?;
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
    if let Some(timing) = result.timing {
        println!("Timing constraints met: {}", timing.constraints_met);
        if let Some(wns) = timing.wns_ns {
            println!("Worst negative slack: {wns} ns");
        }
        if let Some(tns) = timing.tns_ns {
            println!("Total negative slack: {tns} ns");
        }
    }
    Ok(0)
}
