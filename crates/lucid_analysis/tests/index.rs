use std::path::PathBuf;

use alchitry_diagnostics::{FileId, Severity};
use lucid_analysis::{
    AnalysisDatabase, ModuleRef, Project, SourceFile, default_env, global_scope, module_interface,
    module_signature, project_diagnostics, project_index,
};

fn file(db: &AnalysisDatabase, id: u32, name: &str, text: &str) -> SourceFile {
    SourceFile::new(db, FileId(id), PathBuf::from(name), text.to_owned())
}

#[test]
fn project_index_resolves_modules_and_reports_project_duplicates() {
    let db = AnalysisDatabase::default();
    let first = file(
        &db,
        0,
        "a.luc",
        "global Pins {\n    const LED = 1\n}\nmodule alpha () {}\n",
    );
    let second = file(
        &db,
        1,
        "b.luc",
        "global Pins {\n    const LED = 0\n}\nmodule alpha () {}\n",
    );
    let project = Project::new(&db, vec![first, second], Vec::new(), Vec::new(), None);

    let index = project_index(&db, project);
    assert!(matches!(index.module("alpha"), Some(ModuleRef::Lucid(_))));
    assert!(index.global("Pins").is_some());

    let diagnostics = project_diagnostics(&db, project);
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0101")
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0102")
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.labels.len() == 1)
    );
}

#[test]
fn globals_resolve_across_files_and_parameterized_ports_use_concrete_defaults() {
    let db = AnalysisDatabase::default();
    let base = file(&db, 0, "base.luc", "global Base {\n    const TWO = 2\n}\n");
    let child = file(
        &db,
        1,
        "child.luc",
        "global Derived {\n    const WIDTH = Base.TWO + 3\n}\nmodule child #(W = Derived.WIDTH) (input data[W], output result[W]) {\n    always {\n        result = data\n    }\n}\n",
    );
    let project = Project::new(&db, vec![base, child], Vec::new(), Vec::new(), None);

    let index = project_index(&db, project);
    let ModuleRef::Lucid(child_id) = index.module("child").unwrap() else {
        panic!("expected a Lucid module")
    };
    let base_id = index.global("Base").unwrap();
    let globals = global_scope(&db, project, base_id);
    let signature = module_signature(&db, project, child_id);
    assert!(
        signature.params[0].default.is_some(),
        "signature={signature:#?}; globals={globals:#?}"
    );
    let env = default_env(&db, project, child_id);
    let interface = module_interface(&db, project, ModuleRef::Lucid(child_id), *env);

    assert_eq!(interface.params.len(), 1);
    assert_eq!(interface.params[0].name, "W");
    assert_eq!(
        interface.params[0].default.as_ref().unwrap().width(),
        lucid_analysis::value::Width::Bits(3)
    );
    assert_eq!(interface.ports[0].name, "data");
    assert_eq!(
        interface.ports[0].width,
        lucid_analysis::value::Width::Bits(5)
    );
    assert_eq!(interface.ports[1].name, "result");

    let diagnostics = project_diagnostics(&db, project);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
}

#[test]
fn invalid_header_case_rules_are_reported_with_stable_codes() {
    let db = AnalysisDatabase::default();
    let input = file(
        &db,
        0,
        "bad_header.luc",
        "module bad #(width = 2, width = 3) (input Data, input Data) {}\n",
    );
    let project = Project::new(&db, vec![input], Vec::new(), Vec::new(), None);
    let diagnostics = project_diagnostics(&db, project);

    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0103")
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0104")
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0108")
    );
}

#[test]
fn global_enums_and_structs_provide_width_metadata_to_module_interfaces() {
    let db = AnalysisDatabase::default();
    let input = file(
        &db,
        0,
        "types.luc",
        "global Bus {\n    enum State { IDLE, ACTIVE }\n    struct data { low[4], high[8] }\n}\nmodule types (input payload <Bus.data>, input matrix[8][4]) {}\n",
    );
    let project = Project::new(&db, vec![input], Vec::new(), Vec::new(), None);
    let index = project_index(&db, project);
    let global_id = index.global("Bus").unwrap();
    let global = global_scope(&db, project, global_id);
    assert_eq!(global.enums[0].width, 1);
    assert_eq!(global.enums[0].variants.len(), 2);
    assert_eq!(
        global.structs[0].members[0].width,
        lucid_analysis::value::Width::Bits(4)
    );
    assert_eq!(
        global.structs[0].members[1].width,
        lucid_analysis::value::Width::Bits(8)
    );

    let ModuleRef::Lucid(module) = index.module("types").unwrap() else {
        panic!("expected a Lucid module")
    };
    let env = default_env(&db, project, module);
    let interface = module_interface(&db, project, ModuleRef::Lucid(module), *env);
    assert_eq!(
        interface.ports[0].width,
        lucid_analysis::value::Width::Struct(global.structs[0].id)
    );
    assert_eq!(
        interface.ports[1].width,
        lucid_analysis::value::Width::Array(8, Box::new(lucid_analysis::value::Width::Bits(4)))
    );
    let diagnostics = project_diagnostics(&db, project);
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Severity::Error),
        "{diagnostics:#?}"
    );
}

#[test]
fn unknown_parameter_default_names_and_functions_are_reported_once() {
    let db = AnalysisDatabase::default();
    let input = file(
        &db,
        0,
        "unknowns.luc",
        "module bad #(A = missing, B = NotAGlobal.VALUE, C = $unknown(1)) () {}\n",
    );
    let project = Project::new(&db, vec![input], Vec::new(), Vec::new(), None);
    let diagnostics = project_diagnostics(&db, project);
    assert_eq!(
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "L0110")
            .count(),
        1
    );
    assert_eq!(
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "L0111")
            .count(),
        1
    );
    assert_eq!(
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "L0112")
            .count(),
        1
    );
}

#[test]
fn parameter_defaults_are_checked_against_their_constraints() {
    let db = AnalysisDatabase::default();
    let input = file(
        &db,
        0,
        "constraints.luc",
        "module good #(WIDTH = 8d8: WIDTH == 8d8) () {}\nmodule bad #(WIDTH = 8d4: WIDTH == 8d8) () {}\n",
    );
    let project = Project::new(&db, vec![input], Vec::new(), Vec::new(), None);
    let diagnostics = project_diagnostics(&db, project);
    assert_eq!(
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "L0109")
            .count(),
        1,
        "{diagnostics:#?}"
    );
    assert!(diagnostics[0].message.contains("Default value"));
}

#[test]
fn global_duplicate_members_and_reserved_width_enum_variant_are_reported() {
    let db = AnalysisDatabase::default();
    let input = file(
        &db,
        0,
        "globals_err.luc",
        "global Bad {\n    const DUP = 1\n    const DUP = 2\n    enum Mode { IDLE, WIDTH, IDLE }\n    struct BadStruct { BadField[4], ok[4], ok[4] }\n}\nmodule local_enum () {\n    enum Local { A, WIDTH }\n}\n",
    );
    let project = Project::new(&db, vec![input], Vec::new(), Vec::new(), None);
    let diagnostics = project_diagnostics(&db, project);

    assert!(
        diagnostics.iter().any(|d| d.code == "L0105"),
        "{diagnostics:#?}"
    );
    assert_eq!(
        diagnostics.iter().filter(|d| d.code == "L0106").count(),
        2,
        "{diagnostics:#?}"
    );
    assert!(
        diagnostics.iter().filter(|d| d.code == "L0103").count() >= 2,
        "{diagnostics:#?}"
    );
}

#[test]
fn global_constants_resolve_out_of_order_and_handle_cycles_without_hanging() {
    let db = AnalysisDatabase::default();
    let input = file(
        &db,
        0,
        "order.luc",
        "global Ordered {\n    const SECOND = FIRST + 1\n    const FIRST = 4\n    const CYC_A = CYC_B + 1\n    const CYC_B = CYC_A + 1\n}\n",
    );
    let project = Project::new(&db, vec![input], Vec::new(), Vec::new(), None);
    let index = project_index(&db, project);
    let scope = global_scope(&db, project, index.global("Ordered").unwrap());
    let second = scope
        .constants
        .iter()
        .find(|(path, _)| path == &["Ordered", "SECOND"])
        .expect("out-of-order constant SECOND resolved");
    assert_eq!(second.1.value.integer(), Some(num_bigint::BigInt::from(5)));
    assert!(
        !scope
            .constants
            .iter()
            .any(|(path, _)| path == &["Ordered", "CYC_A"])
    );
}

#[test]
fn nested_global_structs_and_enum_width_are_exposed_in_global_scope() {
    let db = AnalysisDatabase::default();
    let input = file(
        &db,
        0,
        "nested.luc",
        "global Types {\n    enum State { A, B, C, D, E }\n    struct inner { x[4] }\n    struct outer { sub<inner>, arr[2]<inner>, bits[State.WIDTH] }\n}\n",
    );
    let project = Project::new(&db, vec![input], Vec::new(), Vec::new(), None);
    let index = project_index(&db, project);
    let scope = global_scope(&db, project, index.global("Types").unwrap());

    let enum_width = scope
        .constants
        .iter()
        .find(|(path, _)| path == &["Types", "State", "WIDTH"])
        .expect("Types.State.WIDTH");
    assert_eq!(
        enum_width.1.value.integer(),
        Some(num_bigint::BigInt::from(3))
    );

    let inner = scope
        .structs
        .iter()
        .find(|s| s.name == "Types.inner")
        .unwrap();
    let outer = scope
        .structs
        .iter()
        .find(|s| s.name == "Types.outer")
        .unwrap();
    assert_eq!(
        outer.members[0].width,
        lucid_analysis::value::Width::Struct(inner.id)
    );
    assert_eq!(
        outer.members[1].width,
        lucid_analysis::value::Width::Array(
            2,
            Box::new(lucid_analysis::value::Width::Struct(inner.id))
        )
    );
    assert_eq!(
        outer.members[2].width,
        lucid_analysis::value::Width::Bits(3)
    );
}

#[test]
fn example_module_overrides_component_module_without_duplicate_error() {
    let db = AnalysisDatabase::default();
    let comp = file(
        &db,
        0,
        "/library/components/helper.luc",
        "module helper (input a) {}\n",
    );
    let example = file(
        &db,
        1,
        "/library/projects/Lucid/demo/helper.luc",
        "module helper (input b[4]) {}\n",
    );
    let project = Project::new(&db, vec![comp, example], Vec::new(), Vec::new(), None);
    let index = project_index(&db, project);
    let ModuleRef::Lucid(module) = index.module("helper").unwrap() else {
        panic!("expected lucid module");
    };
    assert_eq!(module.file(&db).id(&db), example.id(&db));
    let diagnostics = project_diagnostics(&db, project);
    assert!(
        !diagnostics.iter().any(|d| d.code == "L0101"),
        "{diagnostics:#?}"
    );
}

#[test]
fn lucid_and_external_module_with_same_name_report_l0101() {
    use lucid_analysis::{ExternalModule, ModuleInterface};

    let db = AnalysisDatabase::default();
    let lucid = file(&db, 0, "dup.luc", "module shared () {}\n");
    let external = ExternalModule::new(
        &db,
        ModuleInterface {
            name: "shared".to_owned(),
            params: Vec::new(),
            ports: Vec::new(),
        },
        Some((FileId(1), Default::default())),
    );
    let project = Project::new(&db, vec![lucid], Vec::new(), vec![external], None);
    let diagnostics = project_diagnostics(&db, project);
    assert!(
        diagnostics.iter().any(|d| d.code == "L0101"),
        "{diagnostics:#?}"
    );
}
