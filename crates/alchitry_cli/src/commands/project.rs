use std::{error::Error, ffi::OsString, io::Error as IoError, path::PathBuf};

use alchitry_library::ComponentLibrary;
use alchitry_project::Workspace;

use super::{has_error_diagnostics, print_project_diagnostics};
use crate::cli::{load_project_workspace, next_arg_path, require_alp_path, usage_error};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ProjectArgs {
    pub(crate) path: PathBuf,
    pub(crate) component_paths: Vec<PathBuf>,
}

pub(crate) fn parse_project_args(args: &[OsString]) -> Result<ProjectArgs, Box<dyn Error>> {
    let path = PathBuf::from(args.first().ok_or_else(usage_error)?);
    let mut component_paths = Vec::new();
    let mut index = 1;
    while index < args.len() {
        if args[index] == "--components" {
            component_paths.push(next_arg_path(args, &mut index, usage_error)?);
        } else {
            return Err(usage_error().into());
        }
        index += 1;
    }
    require_alp_path(&path, "project expects a .alp file")?;
    Ok(ProjectArgs {
        path,
        component_paths,
    })
}

pub(crate) fn run_lsp(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    if !args.is_empty() {
        return Err(usage_error().into());
    }
    alchitry_lsp::run_stdio().map_err(|error| IoError::other(error.to_string()))?;
    Ok(0)
}

pub(crate) fn run_mcp(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let mut config = alchitry_mcp::McpConfig::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].to_str() {
            Some("--project") => {
                config.default_project = Some(next_arg_path(args, &mut index, usage_error)?);
            }
            Some("--components") => {
                config
                    .component_paths
                    .push(next_arg_path(args, &mut index, usage_error)?);
            }
            Some("--allow-hardware") => {
                config.allow_hardware = true;
            }
            _ => return Err(usage_error().into()),
        }
        index += 1;
    }
    alchitry_mcp::run_stdio(config)?;
    Ok(0)
}

pub(crate) fn run_project(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_project_args(args)?;
    let mut workspace = Workspace::new();
    let library = ComponentLibrary::new(parsed.component_paths);
    let info = load_project_workspace(&mut workspace, &parsed.path, &library)?;
    println!("Project: {}", info.name);
    println!(
        "Board: {}",
        info.board
            .map_or("<unknown>".to_owned(), |board| board.name().to_owned())
    );
    println!("Top: {}", info.top.as_deref().unwrap_or("<none>"));
    println!("Files:");
    for file in &info.files {
        println!(
            "  {:?} {:?} {}",
            file.role,
            file.language,
            file.path.display()
        );
    }
    println!("IP cores:");
    for core in &info.ip_cores {
        println!("  {} ({} files)", core.name, core.files.len());
    }
    let diagnostics = workspace.diagnostics();
    print_project_diagnostics(&workspace, &diagnostics);
    Ok(i32::from(has_error_diagnostics(&diagnostics)))
}
