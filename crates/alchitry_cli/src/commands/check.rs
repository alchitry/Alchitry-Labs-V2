use std::{
    error::Error,
    ffi::OsString,
    fs,
    io::{Error as IoError, ErrorKind},
    path::PathBuf,
};

use alchitry_boards::Board;
use alchitry_diagnostics::LineIndex;
use alchitry_library::ComponentLibrary;
use alchitry_project::{FileRole, Workspace};
use lucid_syntax::{lex, parse};
use sv_adapter::debug_tree;

use super::{has_error_diagnostics, print_diagnostics};
use crate::cli::{
    OutputFormat, apply_workspace_overrides, collect_source_files, find_project_file,
    load_project_workspace, next_arg_lossy, next_arg_path, next_arg_str, parse_board,
    parse_output_format, upsert_files_from_paths, usage_error,
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ParseArgs {
    pub(crate) file: PathBuf,
    pub(crate) show_tokens: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CheckArgs {
    pub(crate) input_paths: Vec<PathBuf>,
    pub(crate) extern_paths: Vec<PathBuf>,
    pub(crate) component_paths: Vec<PathBuf>,
    pub(crate) top: Option<String>,
    pub(crate) board: Option<Board>,
    pub(crate) format: OutputFormat,
    pub(crate) lint: bool,
}

pub(crate) fn parse_parse_args(args: &[OsString]) -> Result<ParseArgs, Box<dyn Error>> {
    let file = args.first().map(PathBuf::from).ok_or_else(usage_error)?;
    let mut show_tokens = false;
    for arg in &args[1..] {
        if arg == "--tokens" {
            show_tokens = true;
        } else {
            return Err(usage_error().into());
        }
    }
    Ok(ParseArgs { file, show_tokens })
}

pub(crate) fn parse_check_args(args: &[OsString]) -> Result<CheckArgs, Box<dyn Error>> {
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
                top = Some(next_arg_lossy(args, &mut index, usage_error)?);
            }
            Some("--board") => {
                let name = next_arg_lossy(args, &mut index, usage_error)?;
                board = Some(parse_board(&name)?);
            }
            Some("--components") => {
                component_paths.push(next_arg_path(args, &mut index, usage_error)?);
            }
            Some("--extern") => {
                extern_paths.push(next_arg_path(args, &mut index, usage_error)?);
            }
            Some("--format") => {
                let value = next_arg_str(args, &mut index, usage_error)?;
                format = parse_output_format(value)?;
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
    Ok(CheckArgs {
        input_paths,
        extern_paths,
        component_paths,
        top,
        board,
        format,
        lint,
    })
}

pub(crate) fn run_parse(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let parsed_args = parse_parse_args(args)?;
    let file = parsed_args.file;

    let text = fs::read_to_string(&file)?;
    let extension = file
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(extension.as_str(), "sv" | "v" | "svh" | "vh") {
        if parsed_args.show_tokens {
            print!("{}", sv_adapter::debug_tokens(&text));
        }
        println!("{}", debug_tree(&file.display().to_string(), &text));
        return Ok(0);
    }

    if parsed_args.show_tokens {
        if extension == "acf" {
            print_acf_tokens(&text);
        } else {
            print_tokens(&text);
        }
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

pub(crate) fn run_check(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_check_args(args)?;

    let external_files = collect_source_files(&parsed.extern_paths)?;
    let mut workspace = Workspace::new();
    workspace.set_lint_enabled(parsed.lint);
    let component_library = ComponentLibrary::new(parsed.component_paths);
    if let Some(project_path) = find_project_file(&parsed.input_paths)? {
        if parsed.input_paths.len() != 1 {
            return Err(IoError::new(
                ErrorKind::InvalidInput,
                "pass either one .alp project/directory or individual source paths",
            )
            .into());
        }
        load_project_workspace(&mut workspace, &project_path, &component_library)?;
        apply_workspace_overrides(&mut workspace, parsed.board, parsed.top);
    } else {
        let input_files = collect_source_files(&parsed.input_paths)?;
        workspace.set_top(parsed.top);
        workspace.set_board(parsed.board);
        upsert_files_from_paths(&mut workspace, &input_files, FileRole::Source)?;
    }
    upsert_files_from_paths(&mut workspace, &external_files, FileRole::Extern)?;
    let diagnostics = workspace.diagnostics();

    print_diagnostics(&workspace, &diagnostics, parsed.format);

    Ok(i32::from(has_error_diagnostics(&diagnostics)))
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
