use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fs,
    io::{Error as IoError, ErrorKind},
    path::{Path, PathBuf},
};

use alchitry_diagnostics::{LineIndex, Severity, render_rich, render_short};
use alchitry_project::{FileRole, Workspace};
use lucid_syntax::{lex, parse};
use sv_adapter::debug_tree;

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
    if show_tokens {
        print_tokens(&text);
    }

    if file
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension.to_ascii_lowercase().as_str(), "sv" | "v"))
    {
        println!("{}", debug_tree(&file.display().to_string(), &text));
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
    let mut top = None;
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

    let input_files = collect_source_files(&input_paths)?;
    let external_files = collect_source_files(&extern_paths)?;
    let mut workspace = Workspace::new();
    workspace.set_lint_enabled(lint);
    workspace.set_top(top);
    for path in input_files {
        let text = fs::read_to_string(&path)?;
        workspace.upsert_file(path, text, FileRole::Source)?;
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

#[derive(Clone, Copy)]
enum OutputFormat {
    Short,
    Rich,
}

fn collect_source_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let mut files = Vec::new();
    for path in paths {
        collect_source_path(path, &mut files)?;
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn collect_source_path(path: &Path, files: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    if path.is_dir() {
        let mut entries = fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        entries.sort();
        for entry in entries {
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
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "luc" | "sv" | "v" | "svh" | "vh"
            )
        })
}

fn print_tokens(text: &str) {
    let mut offset = 0usize;
    for token in lex(text) {
        let end = offset + u32::from(token.len) as usize;
        println!("{:?} {:?}", token.kind, &text[offset..end]);
        offset = end;
    }
}

fn usage_error() -> IoError {
    IoError::new(
        ErrorKind::InvalidInput,
        "usage: alchitry lsp | alchitry parse <file> [--tokens] | alchitry check <paths...> [--top <module>] [--extern <stub>]... [--format short|rich] [--no-lint]",
    )
}
