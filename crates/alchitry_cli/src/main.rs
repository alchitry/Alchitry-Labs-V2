use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fs,
    io::{Error as IoError, ErrorKind},
    path::{Path, PathBuf},
};

use alchitry_diagnostics::{FileId, LineIndex, Severity, render_rich, render_short};
use lucid_analysis::{AnalysisDatabase, Project, SourceFile, project_diagnostics};
use lucid_syntax::{lex, parse};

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
            Some(value) if value.starts_with("--") => return Err(usage_error().into()),
            _ => input_paths.push(PathBuf::from(&args[index])),
        }
        index += 1;
    }
    if input_paths.is_empty() {
        return Err(usage_error().into());
    }

    let input_files = collect_lucid_files(&input_paths)?;
    let external_files = collect_lucid_files(&extern_paths)?;
    let db = AnalysisDatabase::default();
    let files = load_sources(&db, input_files, 0)?;
    let extern_files = load_sources(&db, external_files, files.len())?;
    let project = Project::new(&db, files.clone(), extern_files.clone(), Vec::new(), top);
    let diagnostics = project_diagnostics(&db, project);
    let sources: Vec<_> = files
        .iter()
        .chain(extern_files.iter())
        .map(|file| (file.id(&db), file.path(&db).clone(), file.text(&db).clone()))
        .collect();

    for diagnostic in &diagnostics {
        if let Some((_, path, text)) = sources.iter().find(|(id, _, _)| *id == diagnostic.file) {
            let line_index = LineIndex::new(text);
            let rendered = match format {
                OutputFormat::Short => render_short(diagnostic, path, &line_index),
                OutputFormat::Rich => render_rich(diagnostic, path, text, &line_index),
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

fn collect_lucid_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let mut files = Vec::new();
    for path in paths {
        collect_lucid_path(path, &mut files)?;
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn collect_lucid_path(path: &Path, files: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    if path.is_dir() {
        let mut entries = fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        entries.sort();
        for entry in entries {
            collect_lucid_path(&entry, files)?;
        }
    } else if path.extension().is_some_and(|extension| extension == "luc") {
        files.push(path.to_path_buf());
    } else {
        return Err(IoError::new(
            ErrorKind::InvalidInput,
            format!("expected a .luc file or directory: {}", path.display()),
        )
        .into());
    }
    Ok(())
}

fn load_sources(
    db: &AnalysisDatabase,
    paths: Vec<PathBuf>,
    first_id: usize,
) -> Result<Vec<SourceFile>, Box<dyn Error>> {
    paths
        .into_iter()
        .enumerate()
        .map(|(index, path)| {
            let text = fs::read_to_string(&path)?;
            Ok(SourceFile::new(
                db,
                FileId(u32::try_from(first_id + index)?),
                path,
                text,
            ))
        })
        .collect()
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
        "usage: alchitry parse <file> [--tokens] | alchitry check <paths...> [--top <module>] [--extern <stub.luc>]... [--format short|rich]",
    )
}
