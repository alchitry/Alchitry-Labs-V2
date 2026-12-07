use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use lucid_analysis::{
    AnalysisDatabase, Project, SourceFile, file_diagnostics, project_diagnostics,
};

#[test]
fn project_diagnostics_are_sorted_by_path_then_source_offset() {
    let db = AnalysisDatabase::default();
    let zeta = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("zeta.luc"),
        "module zeta () { sig broken[4] = }".to_owned(),
    );
    let alpha = SourceFile::new(
        &db,
        FileId(1),
        PathBuf::from("alpha.luc"),
        "module alpha () { sig broken[4] = }".to_owned(),
    );
    let project = Project::new(&db, vec![zeta, alpha], Vec::new(), Vec::new(), None);

    let diagnostics = project_diagnostics(&db, project);
    assert!(diagnostics.len() >= 2);
    assert_eq!(diagnostics[0].file, FileId(1));
    assert_eq!(diagnostics.last().unwrap().file, FileId(0));
    let order: Vec<_> = diagnostics
        .iter()
        .map(|diagnostic| {
            let path = match diagnostic.file {
                FileId(0) => "zeta.luc",
                FileId(1) => "alpha.luc",
                _ => unreachable!(),
            };
            (path, diagnostic.range.start())
        })
        .collect();
    assert!(order.windows(2).all(|pair| pair[0] <= pair[1]));
}

#[test]
fn file_diagnostics_filters_the_unified_project_stream() {
    let db = AnalysisDatabase::default();
    let first = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("first.luc"),
        "module first () { sig broken[4] = }".to_owned(),
    );
    let second = SourceFile::new(
        &db,
        FileId(1),
        PathBuf::from("second.luc"),
        "module second () {}".to_owned(),
    );
    let project = Project::new(&db, vec![first, second], Vec::new(), Vec::new(), None);

    let diagnostics = file_diagnostics(&db, project, first);
    assert!(!diagnostics.is_empty());
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.file == FileId(0))
    );
}

#[test]
fn syntax_and_project_semantic_diagnostics_share_one_ordered_stream() {
    let db = AnalysisDatabase::default();
    let first = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("first.luc"),
        "module duplicate () {}".to_owned(),
    );
    let second = SourceFile::new(
        &db,
        FileId(1),
        PathBuf::from("second.luc"),
        "module duplicate () { sig broken[4] = }".to_owned(),
    );
    let project = Project::new(&db, vec![first, second], Vec::new(), Vec::new(), None);

    let diagnostics = project_diagnostics(&db, project);
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0101")
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0001")
    );
    assert!(diagnostics.windows(2).all(|pair| {
        let path = |file| match file {
            FileId(0) => "first.luc",
            _ => "second.luc",
        };
        (
            path(pair[0].file),
            pair[0].range.start(),
            pair[0].severity,
            pair[0].code,
        ) <= (
            path(pair[1].file),
            pair[1].range.start(),
            pair[1].severity,
            pair[1].code,
        )
    }));
}
