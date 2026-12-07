use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use lucid_analysis::{AnalysisDatabase, Project, SourceFile, elaborate, project_diagnostics};

fn source_file(db: &AnalysisDatabase, id: u32, path: &str, text: &str) -> SourceFile {
    SourceFile::new(db, FileId(id), PathBuf::from(path), text.to_owned())
}

#[test]
fn concrete_parameter_bounds_errors_include_the_instance_path_note() {
    let db = AnalysisDatabase::default();
    let child = source_file(
        &db,
        0,
        "child.luc",
        "module child #(W = 8d8) () {\n    sig data[W]\n    always {\n        data[5] = 0\n    }\n}\n",
    );
    let top = source_file(
        &db,
        1,
        "top.luc",
        "module top () {\n    child c (#W(8d4))\n}\n",
    );
    let project = Project::new(
        &db,
        vec![child, top],
        Vec::new(),
        Vec::new(),
        Some("top".to_owned()),
    );

    let tree = elaborate(&db, project).as_ref().unwrap();
    assert_eq!(tree.root.path, "top");
    assert_eq!(tree.root.children[0].path, "top.c");
    let diagnostics = project_diagnostics(&db, project);
    let bounds: Vec<_> = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "L0203")
        .collect();
    assert_eq!(bounds.len(), 1, "{diagnostics:#?}");
    assert!(
        bounds[0]
            .notes
            .iter()
            .any(|note| note.contains("top.c") && note.contains("W = 4"))
    );
}

#[test]
fn recursive_module_instantiation_is_reported_as_a_loop() {
    let db = AnalysisDatabase::default();
    let a = source_file(&db, 0, "a.luc", "module a () {\n    b instanceB ()\n}\n");
    let b = source_file(&db, 1, "b.luc", "module b () {\n    a instanceA ()\n}\n");
    let project = Project::new(
        &db,
        vec![a, b],
        Vec::new(),
        Vec::new(),
        Some("a".to_owned()),
    );

    let diagnostics = project_diagnostics(&db, project);
    let loops: Vec<_> = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "L0415")
        .collect();
    assert_eq!(loops.len(), 1, "{diagnostics:#?}");
    assert!(
        loops[0]
            .notes
            .iter()
            .any(|note| note.contains("a.instanceB.instanceA"))
    );
}
