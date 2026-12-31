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

#[test]
fn unknown_top_module_reports_l0416() {
    let db = AnalysisDatabase::default();
    let file = source_file(&db, 0, "top.luc", "module real_top () {}\n");
    let project = Project::new(
        &db,
        vec![file],
        Vec::new(),
        Vec::new(),
        Some("missing_top".to_owned()),
    );

    assert!(elaborate(&db, project).is_none());
    let diagnostics = project_diagnostics(&db, project);
    assert!(
        diagnostics.iter().any(|d| d.code == "L0416"),
        "{diagnostics:#?}"
    );
}

#[test]
fn external_module_can_be_elaborated_as_top() {
    use lucid_analysis::{
        Direction, ExternalModule, ModuleInterface, ModuleRef, ParamInfo, PortInfo,
        value::{BitList, Value, Width},
    };
    use num_bigint::BigInt;

    let db = AnalysisDatabase::default();
    let external = ExternalModule::new(
        &db,
        ModuleInterface {
            name: "ext_top".to_owned(),
            params: vec![
                ParamInfo {
                    name: "WIDTH".to_owned(),
                    default: Some(Value::Bits(BitList::from_bigint(
                        &BigInt::from(8),
                        8,
                        false,
                    ))),
                    has_default: true,
                    has_constraint: false,
                },
                ParamInfo {
                    name: "REQUIRED".to_owned(),
                    default: None,
                    has_default: false,
                    has_constraint: false,
                },
            ],
            ports: vec![PortInfo {
                name: "clk".to_owned(),
                direction: Direction::Input,
                signed: false,
                width: Width::Bits(1),
                sv_dims: None,
                sv_unpacked_dims: Vec::new(),
                sv_dims_default_only: false,
            }],
        },
        None,
    );
    let project = Project::new(
        &db,
        Vec::new(),
        Vec::new(),
        vec![external],
        Some("ext_top".to_owned()),
    );

    let tree = elaborate(&db, project).as_ref().unwrap();
    assert_eq!(tree.root.path, "ext_top");
    assert!(matches!(tree.root.module, ModuleRef::External(_)));
    assert_eq!(tree.root.env.values(&db).len(), 2);
    assert!(tree.root.children.is_empty());
}

#[test]
fn instance_array_with_per_instance_params_creates_indexed_paths() {
    let db = AnalysisDatabase::default();
    let child = source_file(
        &db,
        0,
        "child.luc",
        "module child #(ID = 8d0) (output o[8]) {\n    always { o = ID; }\n}\n",
    );
    let top = source_file(
        &db,
        1,
        "top.luc",
        "module top (output o[2][8]) {\n    child c[2] (#ID({8d1, 8d2}), .o(o))\n}\n",
    );
    let project = Project::new(
        &db,
        vec![child, top],
        Vec::new(),
        Vec::new(),
        Some("top".to_owned()),
    );

    let tree = elaborate(&db, project).as_ref().unwrap();
    let paths: Vec<_> = tree.root.children.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, vec!["top.c[0]", "top.c[1]"]);
}
