use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
};

use alchitry_diagnostics::{FileId, LineIndex, Severity};
use lucid_analysis::{AnalysisDatabase, Project, SourceFile, project_diagnostics};
use salsa::Setter as _;

#[test]
fn component_library_checks_without_errors_using_xilinx_stubs() -> Result<(), Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let corpus = root.join("../lucid_syntax/test_data/corpus/library/components");
    let stubs = root.join("test_data/externs/xilinx.luc");
    let (diagnostics, paths) = check_project(&[corpus], &[stubs], None)?;
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "{}", format_errors(&errors, &paths));
    let warnings = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Warning)
        .count();
    insta::assert_snapshot!("components_warning_count", warnings.to_string());
    Ok(())
}

#[test]
fn every_example_project_checks_with_components_and_xilinx_stubs() -> Result<(), Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let corpus = root.join("../lucid_syntax/test_data/corpus/library");
    let components = corpus.join("components");
    let projects = corpus.join("projects/Lucid");
    let stubs = root.join("test_data/externs/xilinx.luc");
    let mut project_dirs: Vec<_> = fs::read_dir(&projects)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join("source").is_dir())
        .collect();
    project_dirs.sort();

    for project_dir in project_dirs {
        let project_name = project_dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let (diagnostics, paths) = check_project(
            &[components.clone(), project_dir.join("source")],
            &[stubs.clone()],
            Some("alchitry_top".to_owned()),
        )?;
        let errors: Vec<_> = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == Severity::Error)
            .collect();
        assert!(
            errors.is_empty(),
            "project {project_name}: {}",
            format_errors(&errors, &paths)
        );
        let warnings = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == Severity::Warning)
            .count();
        let snapshot_name = format!(
            "project_{}_warning_count",
            project_name.replace([' ', '-'], "_").to_lowercase()
        );
        insta::assert_snapshot!(snapshot_name, warnings.to_string());
    }
    Ok(())
}

fn check_project(
    paths: &[PathBuf],
    extern_paths: &[PathBuf],
    top: Option<String>,
) -> Result<(Vec<alchitry_diagnostics::Diagnostic>, Vec<PathBuf>), Box<dyn Error>> {
    let mut source_paths = Vec::new();
    for path in paths {
        collect_lucid_files(path, &mut source_paths)?;
    }
    source_paths.sort();
    source_paths.dedup();
    let mut external_paths = Vec::new();
    for path in extern_paths {
        collect_lucid_files(path, &mut external_paths)?;
    }
    external_paths.sort();
    external_paths.dedup();
    let paths = source_paths
        .iter()
        .chain(external_paths.iter())
        .cloned()
        .collect();

    let db = AnalysisDatabase::default();
    let files = load_sources(&db, source_paths, 0)?;
    let extern_files = load_sources(&db, external_paths, files.len())?;
    let project = Project::new(&db, files, extern_files, Vec::new(), top);
    Ok((project_diagnostics(&db, project), paths))
}

fn format_errors(errors: &[&alchitry_diagnostics::Diagnostic], paths: &[PathBuf]) -> String {
    errors
        .iter()
        .map(|diagnostic| {
            let path = paths
                .get(diagnostic.file.0 as usize)
                .cloned()
                .unwrap_or_default();
            let text = fs::read_to_string(&path).unwrap_or_default();
            let (line, column) = LineIndex::new(&text).line_col(diagnostic.range.start());
            format!(
                "{}:{line}:{column}: {}[{}]: {}\n",
                path.display(),
                diagnostic.severity.as_str(),
                diagnostic.code,
                diagnostic.message
            )
        })
        .collect()
}

#[test]
fn semantic_checking_survives_every_prefix_truncation_of_corpus_files() -> Result<(), Box<dyn Error>>
{
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../lucid_syntax/test_data/corpus/library/components");
    let paths = [
        root.join("Conditioning/reset_conditioner.luc"),
        root.join("Internal/xilinx_probe.luc"),
    ];
    for (file_id, path) in paths.into_iter().enumerate() {
        let text = fs::read_to_string(&path)?;
        let mut db = AnalysisDatabase::default();
        let file = SourceFile::new(
            &db,
            FileId(u32::try_from(file_id)?),
            path.clone(),
            text.clone(),
        );
        let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);
        let offsets: Vec<_> = text
            .char_indices()
            .map(|(offset, _)| offset)
            .chain(std::iter::once(text.len()))
            .collect();
        for offset in offsets {
            let prefix = &text[..offset];
            file.set_text(&mut db).to(prefix.to_owned());
            let diagnostics = project_diagnostics(&db, project);
            assert!(
                diagnostics
                    .iter()
                    .all(|diagnostic| { usize::from(diagnostic.range.end()) <= prefix.len() })
            );
        }
    }
    Ok(())
}

fn collect_lucid_files(path: &Path, output: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    if path.is_dir() {
        let mut entries: Vec<_> = fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<_, _>>()?;
        entries.sort();
        for entry in entries {
            collect_lucid_files(&entry, output)?;
        }
    } else if path.extension().is_some_and(|extension| extension == "luc") {
        output.push(path.to_path_buf());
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
            Ok(SourceFile::new(
                db,
                FileId(u32::try_from(first_id + index)?),
                path.clone(),
                fs::read_to_string(path)?,
            ))
        })
        .collect()
}
