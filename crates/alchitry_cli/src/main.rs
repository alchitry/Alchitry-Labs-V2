use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fs,
    io::{Error as IoError, ErrorKind},
    path::{Path, PathBuf},
};

use alchitry_boards::Board;
use alchitry_build::{BuildConfig, build as build_project};
use alchitry_diagnostics::{LineIndex, Severity, render_rich, render_short};
use alchitry_library::ComponentLibrary;
use alchitry_project::{FileRole, Workspace};
use lucid_syntax::{lex, parse};
use sv_adapter::debug_tree;

mod sim;
mod toolchain;

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    }
}

fn run() -> Result<i32, Box<dyn Error>> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.first().map(OsString::as_os_str) {
        Some(command) if command == OsStr::new("lsp") => {
            if args.len() != 1 {
                return Err(usage_error().into());
            }
            alchitry_lsp::run_stdio().map_err(|error| IoError::other(error.to_string()))?;
            Ok(0)
        }
        Some(command) if command == OsStr::new("parse") => run_parse(&args[1..]),
        Some(command) if command == OsStr::new("check") => run_check(&args[1..]),
        Some(command) if command == OsStr::new("project") => run_project(&args[1..]),
        Some(command) if command == OsStr::new("translate") => run_translate(&args[1..]),
        Some(command) if command == OsStr::new("build") => run_build(&args[1..]),
        Some(command) if command == OsStr::new("sim") => sim::run(&args[1..]),
        Some(command) if command == OsStr::new("toolchain") => toolchain::run(&args[1..]),
        _ => Err(usage_error().into()),
    }
}

fn run_parse(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let file = args.first().map(PathBuf::from).ok_or_else(usage_error)?;
    let mut show_tokens = false;
    for arg in &args[1..] {
        if arg == "--tokens" {
            show_tokens = true;
        } else {
            return Err(usage_error().into());
        }
    }

    let text = fs::read_to_string(&file)?;
    let extension = file
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if show_tokens {
        if extension == "acf" {
            print_acf_tokens(&text);
        } else {
            print_tokens(&text);
        }
    }

    if file
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension.to_ascii_lowercase().as_str(), "sv" | "v"))
    {
        println!("{}", debug_tree(&file.display().to_string(), &text));
        return Ok(0);
    }

    if extension == "acf" {
        let parsed = acf_syntax::parse(&text);
        println!("{:#?}", parsed.syntax_node());
        let index = LineIndex::new(&text);
        for error in parsed.errors() {
            let (line, column) = index.line_col(error.range.start());
            println!("{line}:{column}: {}", error.message);
        }
        return Ok(0);
    }

    let parsed = parse(&text);
    println!("{:#?}", parsed.syntax_node());
    let index = LineIndex::new(&text);
    for error in parsed.errors() {
        let (line, column) = index.line_col(error.range.start());
        println!("{line}:{column}: {}", error.message);
    }
    Ok(0)
}

fn run_check(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let mut input_paths = Vec::new();
    let mut extern_paths = Vec::new();
    let mut component_paths = Vec::new();
    let mut top = None;
    let mut board = None;
    let mut format = OutputFormat::Short;
    let mut lint = true;
    let mut index = 0;
    while index < args.len() {
        match args[index].to_str() {
            Some("--top") => {
                index += 1;
                top = Some(
                    args.get(index)
                        .ok_or_else(usage_error)?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            Some("--board") => {
                index += 1;
                let name = args.get(index).ok_or_else(usage_error)?.to_string_lossy();
                board = Some(Board::from_name(&name).ok_or_else(|| {
                    IoError::new(ErrorKind::InvalidInput, format!("unknown board: {name}"))
                })?);
            }
            Some("--components") => {
                index += 1;
                component_paths.push(PathBuf::from(args.get(index).ok_or_else(usage_error)?));
            }
            Some("--extern") => {
                index += 1;
                extern_paths.push(PathBuf::from(args.get(index).ok_or_else(usage_error)?));
            }
            Some("--format") => {
                index += 1;
                format = match args.get(index).and_then(|value| value.to_str()) {
                    Some("short") => OutputFormat::Short,
                    Some("rich") => OutputFormat::Rich,
                    _ => return Err(usage_error().into()),
                };
            }
            Some("--no-lint") => lint = false,
            Some(value) if value.starts_with("--") => return Err(usage_error().into()),
            _ => input_paths.push(PathBuf::from(&args[index])),
        }
        index += 1;
    }
    if input_paths.is_empty() {
        return Err(usage_error().into());
    }

    let external_files = collect_source_files(&extern_paths)?;
    let mut workspace = Workspace::new();
    workspace.set_lint_enabled(lint);
    let component_library = ComponentLibrary::new(component_paths);
    if let Some(project_path) = find_project_file(&input_paths)? {
        if input_paths.len() != 1 {
            return Err(IoError::new(
                ErrorKind::InvalidInput,
                "pass either one .alp project/directory or individual source paths",
            )
            .into());
        }
        let text = fs::read_to_string(&project_path)?;
        workspace.load_project(project_path, text, &component_library);
        if let Some(board) = board {
            workspace.set_board(Some(board));
        }
        if top.is_some() {
            workspace.set_top(top);
        }
    } else {
        let input_files = collect_source_files(&input_paths)?;
        workspace.set_top(top);
        workspace.set_board(board);
        for path in input_files {
            let text = fs::read_to_string(&path)?;
            workspace.upsert_file(path, text, FileRole::Source)?;
        }
    }
    for path in external_files {
        let text = fs::read_to_string(&path)?;
        workspace.upsert_file(path, text, FileRole::Extern)?;
    }
    let diagnostics = workspace.diagnostics();

    for diagnostic in &diagnostics {
        if let Some(file) = workspace.file(diagnostic.file) {
            let line_index = LineIndex::new(&file.text);
            let rendered = match format {
                OutputFormat::Short => render_short(diagnostic, &file.path, &line_index),
                OutputFormat::Rich => render_rich(diagnostic, &file.path, &file.text, &line_index),
            };
            println!("{rendered}");
        }
    }

    Ok(i32::from(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error),
    ))
}

fn run_project(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let path = PathBuf::from(args.first().ok_or_else(usage_error)?);
    let mut component_paths = Vec::new();
    let mut index = 1;
    while index < args.len() {
        if args[index] == "--components" {
            index += 1;
            component_paths.push(PathBuf::from(args.get(index).ok_or_else(usage_error)?));
        } else {
            return Err(usage_error().into());
        }
        index += 1;
    }
    if path.extension().and_then(|extension| extension.to_str()) != Some("alp") {
        return Err(IoError::new(ErrorKind::InvalidInput, "project expects a .alp file").into());
    }
    let text = fs::read_to_string(&path)?;
    let mut workspace = Workspace::new();
    let info = workspace.load_project(path, text, &ComponentLibrary::new(component_paths));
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
    for diagnostic in &diagnostics {
        if let Some(file) = workspace.file(diagnostic.file) {
            let line_index = LineIndex::new(&file.text);
            println!("{}", render_short(diagnostic, &file.path, &line_index));
        }
    }
    Ok(i32::from(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error),
    ))
}

fn run_translate(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let path = PathBuf::from(args.first().ok_or_else(usage_error)?);
    let mut output_directory = None;
    let mut index = 1;
    while index < args.len() {
        if args[index] == "--out" {
            index += 1;
            output_directory = Some(PathBuf::from(args.get(index).ok_or_else(usage_error)?));
        } else {
            return Err(usage_error().into());
        }
        index += 1;
    }
    if !has_extension(&path, "alp") {
        return Err(IoError::new(
            ErrorKind::InvalidInput,
            "translate expects a .alp project file",
        )
        .into());
    }
    let text = fs::read_to_string(&path)?;
    let mut workspace = Workspace::new();
    workspace.load_project(path.clone(), text, &ComponentLibrary::default());
    let diagnostics = workspace.diagnostics();
    print_project_diagnostics(&workspace, &diagnostics);
    if diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error)
    {
        return Ok(1);
    }
    let translation = workspace.translate();
    print_project_diagnostics(&workspace, &translation.diagnostics);
    if translation
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error)
    {
        return Ok(1);
    }
    let directory = output_directory.unwrap_or_else(|| {
        path.parent()
            .unwrap_or_else(|| Path::new("."))
            .join("build")
            .join("source")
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

fn run_build(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let path = PathBuf::from(args.first().ok_or_else(usage_error)?);
    if !has_extension(&path, "alp") {
        return Err(
            IoError::new(ErrorKind::InvalidInput, "build expects a .alp project file").into(),
        );
    }
    let mut config = BuildConfig::default();
    let mut index = 1;
    while index < args.len() {
        match args[index].to_str() {
            Some("--vivado") => {
                index += 1;
                config.vivado_path = Some(PathBuf::from(args.get(index).ok_or_else(usage_error)?));
            }
            Some("--icecube") => {
                index += 1;
                config.icecube_path = Some(PathBuf::from(args.get(index).ok_or_else(usage_error)?));
            }
            Some("--icecube-license") => {
                index += 1;
                config.icecube_license =
                    Some(PathBuf::from(args.get(index).ok_or_else(usage_error)?));
            }
            Some("--tclsh") => {
                index += 1;
                config.tclsh_path = PathBuf::from(args.get(index).ok_or_else(usage_error)?);
            }
            Some("--jobs") => {
                index += 1;
                config.jobs = args
                    .get(index)
                    .and_then(|value| value.to_str())
                    .ok_or_else(usage_error)?
                    .parse()?;
                if config.jobs == 0 {
                    return Err(
                        IoError::new(ErrorKind::InvalidInput, "--jobs must be positive").into(),
                    );
                }
            }
            _ => return Err(usage_error().into()),
        }
        index += 1;
    }
    let text = fs::read_to_string(&path)?;
    let mut workspace = Workspace::new();
    workspace.load_project(path.clone(), text, &ComponentLibrary::default());
    let directory = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("build");
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    let result = build_project(&mut workspace, &directory, &config, &cancelled, |line| {
        println!("{line}")
    })?;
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

pub(crate) fn print_project_diagnostics(
    workspace: &Workspace,
    diagnostics: &[alchitry_diagnostics::Diagnostic],
) {
    for diagnostic in diagnostics {
        if let Some(file) = workspace.file(diagnostic.file) {
            let line_index = LineIndex::new(&file.text);
            println!("{}", render_short(diagnostic, &file.path, &line_index));
        }
    }
}

#[derive(Clone, Copy)]
enum OutputFormat {
    Short,
    Rich,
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

fn print_tokens(text: &str) {
    let mut offset = 0usize;
    for token in lex(text) {
        let end = offset + u32::from(token.len) as usize;
        println!("{:?} {:?}", token.kind, &text[offset..end]);
        offset = end;
    }
}

fn print_acf_tokens(text: &str) {
    let mut offset = 0usize;
    for token in acf_syntax::lex(text) {
        let end = offset + u32::from(token.len) as usize;
        println!("{:?} {:?}", token.kind, &text[offset..end]);
        offset = end;
    }
}

fn usage_error() -> IoError {
    IoError::new(
        ErrorKind::InvalidInput,
        "usage: alchitry lsp | alchitry parse <file> [--tokens] | alchitry check <paths...> [--top <module>] [--board <board>] [--components <dir>]... [--extern <stub>]... [--format short|rich] [--no-lint] | alchitry project <file.alp> [--components <dir>]... | alchitry translate <file.alp> [--out dir] | alchitry build <file.alp> [--vivado dir] [--icecube dir] [--icecube-license file] [--tclsh path] [--jobs n] | alchitry sim <project.alp | paths...> [TESTS...] [-k <pattern>] [--simulator icarus|verilator] [--trace fst|vcd|none] [--out <dir>] [--jobs N] [--report <file.json>] | alchitry toolchain status|install|update|use|remove",
    )
}
