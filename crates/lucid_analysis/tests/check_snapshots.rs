use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
};

use alchitry_diagnostics::{FileId, render_short};
use lucid_analysis::{AnalysisDatabase, Project, SourceFile, project_diagnostics};

#[test]
fn check_fixture_snapshots() -> Result<(), Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/check");
    let mut fixtures = Vec::new();
    collect_fixtures(&root, &mut fixtures)?;
    fixtures.sort();

    for path in fixtures {
        let text = fs::read_to_string(&path)?;
        let (sources, top) = split_fixture(&path, &text);
        let db = AnalysisDatabase::default();
        let files = sources
            .iter()
            .enumerate()
            .map(|(index, (name, text))| {
                SourceFile::new(
                    &db,
                    FileId(u32::try_from(index).expect("fixture has fewer than u32::MAX files")),
                    PathBuf::from(name),
                    text.clone(),
                )
            })
            .collect();
        let project = Project::new(&db, files, Vec::new(), Vec::new(), top.clone());
        assert_eq!(project.top(&db).as_deref(), top.as_deref());
        let diagnostics = project_diagnostics(&db, project);
        let rendered = diagnostics
            .iter()
            .map(|diagnostic| {
                let (_, text) = sources
                    .iter()
                    .find(|(name, _)| name == &path_for_id(diagnostic.file, &sources))
                    .expect("diagnostic points to a fixture source");
                let index = alchitry_diagnostics::LineIndex::new(text);
                format!(
                    "{}\n",
                    render_short(
                        diagnostic,
                        Path::new(&path_for_id(diagnostic.file, &sources)),
                        &index
                    )
                )
            })
            .collect::<String>();
        let relative = path.strip_prefix(&root)?.to_string_lossy();
        let snapshot_name = relative.replace('/', "__").replace('\\', "__");
        insta::assert_snapshot!(snapshot_name, rendered);
    }
    Ok(())
}

fn path_for_id(file: FileId, sources: &[(String, String)]) -> String {
    sources
        .get(file.0 as usize)
        .map(|(name, _)| name.clone())
        .unwrap_or_default()
}

fn collect_fixtures(path: &Path, fixtures: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(path)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_fixtures(&path, fixtures)?;
        } else if path.extension().is_some_and(|extension| extension == "luc") {
            fixtures.push(path);
        }
    }
    Ok(())
}

fn split_fixture(path: &Path, text: &str) -> (Vec<(String, String)>, Option<String>) {
    let mut files = Vec::new();
    let mut current_name = None;
    let mut current_text = String::new();
    let mut top = None;

    for line in text.lines() {
        if let Some(name) = line.strip_prefix("//- file: ") {
            if let Some(name) = current_name.take() {
                files.push((name, std::mem::take(&mut current_text)));
            }
            current_name = Some(name.to_owned());
        } else if let Some(name) = line.strip_prefix("//- top: ") {
            top = Some(name.to_owned());
        } else {
            if current_name.is_none() {
                current_name = Some(
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("fixture.luc")
                        .to_owned(),
                );
            }
            current_text.push_str(line);
            current_text.push('\n');
        }
    }
    if let Some(name) = current_name {
        files.push((name, current_text));
    }
    (files, top)
}
