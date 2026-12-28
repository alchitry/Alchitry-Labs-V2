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
        Some(command) if command == OsStr::new("mcp") => project::run_mcp(&args[1..]),
        Some(command) if command == OsStr::new("parse") => check::run_parse(&args[1..]),
        Some(command) if command == OsStr::new("check") => check::run_check(&args[1..]),
        Some(command) if command == OsStr::new("project") => project::run_project(&args[1..]),
        Some(command) if command == OsStr::new("translate") => build::run_translate(&args[1..]),
        Some(command) if command == OsStr::new("build") => build::run_build(&args[1..]),
        Some(command) if command == OsStr::new("timing") => build::run_timing(&args[1..]),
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

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use crate::cli::{collect_source_files, find_project_file};

    static DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-cli-mod-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn collect_source_files_walks_recursively_skips_ignored_dirs_and_sorts_dedups() {
        let dir = TempDir::new("sources");
        let src = dir.0.join("src");
        let nested = src.join("sub");
        let hidden = dir.0.join(".hidden");
        let target = dir.0.join("target");
        let node_modules = dir.0.join("node_modules");
        for d in [&nested, &hidden, &target, &node_modules] {
            fs::create_dir_all(d).unwrap();
        }

        let top_luc = src.join("top.luc");
        let helper_sv = nested.join("HELPER.SV");
        let pins_acf = nested.join("pins.ACF");
        fs::write(&top_luc, "").unwrap();
        fs::write(&helper_sv, "").unwrap();
        fs::write(&pins_acf, "").unwrap();
        fs::write(hidden.join("ignored.luc"), "").unwrap();
        fs::write(target.join("ignored.sv"), "").unwrap();
        fs::write(node_modules.join("ignored.v"), "").unwrap();

        let files = collect_source_files(&[dir.0.clone(), top_luc.clone()]).unwrap();
        assert_eq!(files, vec![helper_sv, pins_acf, top_luc]);

        let bad = dir.0.join("notes.txt");
        fs::write(&bad, "hi").unwrap();
        assert!(collect_source_files(&[bad]).is_err());
    }

    #[test]
    fn find_project_file_handles_none_direct_nested_and_multiple_projects() {
        let dir = TempDir::new("projects");
        assert_eq!(
            find_project_file(std::slice::from_ref(&dir.0)).unwrap(),
            None
        );

        let nested = dir.0.join("sub");
        let ignored = dir.0.join(".git");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&ignored).unwrap();
        fs::write(ignored.join("ignored.alp"), "{}").unwrap();

        let first = nested.join("a.alp");
        fs::write(&first, "{}").unwrap();
        assert_eq!(
            find_project_file(std::slice::from_ref(&first)).unwrap(),
            Some(first.clone())
        );
        assert_eq!(
            find_project_file(&[dir.0.clone(), first.clone()]).unwrap(),
            Some(first.clone())
        );

        let second = dir.0.join("b.alp");
        fs::write(&second, "{}").unwrap();
        let err = find_project_file(std::slice::from_ref(&dir.0)).unwrap_err();
        assert!(err.to_string().contains("multiple .alp projects found"));
    }
}
