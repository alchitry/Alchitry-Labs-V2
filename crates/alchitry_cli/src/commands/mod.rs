pub(crate) mod build;
pub(crate) mod check;
pub(crate) mod load;
pub(crate) mod project;
pub(crate) mod sim;
pub(crate) mod toolchain;

use std::{
    error::Error,
    ffi::{OsStr, OsString},
};

use alchitry_diagnostics::{Diagnostic, LineIndex, Severity, render_rich, render_short};
use alchitry_project::Workspace;

use crate::cli::{OutputFormat, usage_error};

pub(crate) fn run() -> Result<i32, Box<dyn Error>> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    run_with_args(&args)
}

pub(crate) fn run_with_args(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    match args.first().map(OsString::as_os_str) {
        Some(command) if command == OsStr::new("lsp") => project::run_lsp(&args[1..]),
        Some(command) if command == OsStr::new("parse") => check::run_parse(&args[1..]),
        Some(command) if command == OsStr::new("check") => check::run_check(&args[1..]),
        Some(command) if command == OsStr::new("project") => project::run_project(&args[1..]),
        Some(command) if command == OsStr::new("translate") => build::run_translate(&args[1..]),
        Some(command) if command == OsStr::new("build") => build::run_build(&args[1..]),
        Some(command) if command == OsStr::new("load") => load::run_load(&args[1..]),
        Some(command) if command == OsStr::new("erase") => load::run_erase(&args[1..]),
        Some(command) if command == OsStr::new("boards") => load::run_boards(&args[1..]),
        Some(command) if command == OsStr::new("sim") => sim::run(&args[1..]),
        Some(command) if command == OsStr::new("toolchain") => toolchain::run(&args[1..]),
        _ => Err(usage_error().into()),
    }
}

pub(crate) fn print_diagnostics(
    workspace: &Workspace,
    diagnostics: &[Diagnostic],
    format: OutputFormat,
) {
    for diagnostic in diagnostics {
        if let Some(file) = workspace.file(diagnostic.file) {
            let line_index = LineIndex::new(&file.text);
            let rendered = match format {
                OutputFormat::Short => render_short(diagnostic, &file.path, &line_index),
                OutputFormat::Rich => render_rich(diagnostic, &file.path, &file.text, &line_index),
            };
            println!("{rendered}");
        }
    }
}

pub(crate) fn print_project_diagnostics(workspace: &Workspace, diagnostics: &[Diagnostic]) {
    print_diagnostics(workspace, diagnostics, OutputFormat::Short);
}

pub(crate) fn has_error_diagnostics(diagnostics: &[Diagnostic]) -> bool {
    diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error)
}
