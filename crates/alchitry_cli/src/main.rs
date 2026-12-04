use std::{
    error::Error,
    fs,
    io::{Error as IoError, ErrorKind},
    path::PathBuf,
};

use lucid_syntax::{lex, parse};

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("parse")) {
        return Err(usage_error().into());
    }
    let file = args.next().map(PathBuf::from).ok_or_else(usage_error)?;
    let mut show_tokens = false;
    for arg in args {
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
    for error in parsed.errors() {
        let offset = u32::from(error.range.start()) as usize;
        let (line, column) = line_column(&text, offset);
        println!("{line}:{column}: {}", error.message);
    }
    Ok(())
}

fn print_tokens(text: &str) {
    let mut offset = 0usize;
    for token in lex(text) {
        let end = offset + u32::from(token.len) as usize;
        println!("{:?} {:?}", token.kind, &text[offset..end]);
        offset = end;
    }
}

fn line_column(text: &str, offset: usize) -> (usize, usize) {
    let prefix = &text[..offset.min(text.len())];
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = prefix
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .chars()
        .count()
        + 1;
    (line, column)
}

fn usage_error() -> IoError {
    IoError::new(
        ErrorKind::InvalidInput,
        "usage: alchitry parse <file> [--tokens]",
    )
}
