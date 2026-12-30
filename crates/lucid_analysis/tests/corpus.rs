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
    let corpus = root.join("../alchitry_library/library/components");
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
    let corpus = root.join("../alchitry_library/library");
    let components = corpus.join("components");
    let projects = corpus.join("projects/Lucid");
    let stubs = root.join("test_data/externs/xilinx.luc");
    let mut project_dirs: Vec<_> = fs::read_dir(&projects)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join("source").is_dir())
        .collect();
    project_dirs.sort();

    let mut component_paths = Vec::new();
    collect_lucid_files(&components, &mut component_paths)?;
    component_paths.sort();
    component_paths.dedup();
    let component_sources: Vec<(PathBuf, String)> = component_paths
        .into_iter()
        .map(|p| {
            let text = fs::read_to_string(&p).unwrap();
            (p, text)
        })
        .collect();
    let stub_text = fs::read_to_string(&stubs)?;

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .min(project_dirs.len().max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<(String, usize)>>> = (0..project_dirs.len())
        .map(|_| std::sync::Mutex::new(None))
        .collect();

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let component_sources = &component_sources;
            let stubs = &stubs;
            let stub_text = &stub_text;
            let project_dirs = &project_dirs;
            let next = &next;
            let results = &results;
            scope.spawn(move || {
                // Keep one Salsa database per worker so all ~100 library components and
                // Xilinx stubs are parsed/lowered once per worker instead of once per project.
                let db = AnalysisDatabase::default();
                let base_files: Vec<SourceFile> = component_sources
                    .iter()
                    .enumerate()
                    .map(|(idx, (path, text))| {
                        SourceFile::new(&db, FileId(idx as u32), path.clone(), text.clone())
                    })
                    .collect();
                let base_paths: Vec<PathBuf> =
                    component_sources.iter().map(|(p, _)| p.clone()).collect();
                let extern_file =
                    SourceFile::new(&db, FileId(10_000), stubs.clone(), stub_text.clone());

                loop {
                    let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(project_dir) = project_dirs.get(idx) else {
                        break;
                    };
                    let project_name = project_dir
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy();
                    let mut proj_source_paths = Vec::new();
                    collect_lucid_files(&project_dir.join("source"), &mut proj_source_paths)
                        .unwrap();
                    proj_source_paths.sort();
                    proj_source_paths.dedup();

                    let mut files = base_files.clone();
                    let mut paths = base_paths.clone();
                    let next_id_base = files.len();
                    for (offset, path) in proj_source_paths.into_iter().enumerate() {
                        let text = fs::read_to_string(&path).unwrap();
                        files.push(SourceFile::new(
                            &db,
                            FileId((next_id_base + offset) as u32),
                            path.clone(),
                            text,
                        ));
                        paths.push(path);
                    }
                    let project = Project::new(
                        &db,
                        files,
                        vec![extern_file],
                        Vec::new(),
                        Some("alchitry_top".to_owned()),
                    );
                    let diagnostics = project_diagnostics(&db, project);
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
                    *results[idx].lock().unwrap() = Some((snapshot_name, warnings));
                }
            });
        }
    });

    for slot in results {
        let (snapshot_name, warnings) = slot.into_inner().unwrap().unwrap();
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

fn truncation_offsets(text: &str, include_mid_tokens: bool) -> Vec<usize> {
    let mut offsets = vec![0usize, text.len()];
    let mut pos = 0usize;
    let mut non_trivia_idx = 0usize;
    for token in lucid_syntax::lexer::lex(text) {
        let len = usize::from(token.len);
        let end = pos + len;
        if !token.kind.is_trivia() {
            if include_mid_tokens || non_trivia_idx.is_multiple_of(3) {
                offsets.push(pos);
                offsets.push(end);
            }
            if include_mid_tokens && len >= 2 {
                let mut mid = pos + len / 2;
                while mid < end && !text.is_char_boundary(mid) {
                    mid += 1;
                }
                if mid < end {
                    offsets.push(mid);
                }
            }
            non_trivia_idx += 1;
        }
        pos = end;
    }
    offsets.sort_unstable();
    offsets.dedup();
    offsets
}

#[test]
fn semantic_checking_survives_every_prefix_truncation_of_corpus_files() -> Result<(), Box<dyn Error>>
{
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../alchitry_library/library/components");
    let cases = [
        (root.join("Conditioning/reset_conditioner.luc"), true),
        (root.join("Debug/dbg_core_simple.luc"), false),
    ];
    std::thread::scope(|scope| {
        for (file_id, (path, include_mid_tokens)) in cases.into_iter().enumerate() {
            scope.spawn(move || {
                let text = fs::read_to_string(&path).unwrap();
                let mut db = AnalysisDatabase::default();
                let file = SourceFile::new(
                    &db,
                    FileId(u32::try_from(file_id).unwrap()),
                    path.clone(),
                    text.clone(),
                );
                let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);
                for offset in truncation_offsets(&text, include_mid_tokens) {
                    let prefix = &text[..offset];
                    file.set_text(&mut db).to(prefix.to_owned());
                    let diagnostics = project_diagnostics(&db, project);
                    assert!(
                        diagnostics
                            .iter()
                            .all(|diagnostic| usize::from(diagnostic.range.end()) <= prefix.len())
                    );
                }
            });
        }
    });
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
