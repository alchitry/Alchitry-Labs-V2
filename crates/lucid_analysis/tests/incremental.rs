use std::path::PathBuf;

use lucid_analysis::{
    AnalysisDatabase, ModuleRef, Project, SourceFile, check_module, default_env, module_signature,
    project_index,
};
use salsa::{Database as _, Setter as _};

#[test]
fn inserting_a_blank_line_above_a_module_does_not_reexecute_its_signature() {
    let mut db = AnalysisDatabase::default();
    let text = "module first () {}\nmodule second #(WIDTH = 8d8) (input data[WIDTH]) {}\n";
    let file = SourceFile::new(
        &db,
        alchitry_diagnostics::FileId(0),
        PathBuf::from("modules.luc"),
        text.to_owned(),
    );
    let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);
    let signature_key = {
        let index = project_index(&db, project);
        let second = match index.module("second").unwrap() {
            ModuleRef::Lucid(module) => module,
            ModuleRef::External(_) => panic!("expected a Lucid module"),
        };
        db.start_event_log();
        let _ = module_signature(&db, project, second);
        db.take_event_log()
            .into_iter()
            .find_map(|(ingredient, key)| {
                db.ingredient_debug_name(ingredient)
                    .contains("module_signature")
                    .then_some(key)
            })
            .expect("module signature query was executed while priming")
    };
    db.start_event_log();
    file.set_text(&mut db).to(format!("\n{text}"));
    let index = project_index(&db, project);
    let second = match index.module("second").unwrap() {
        ModuleRef::Lucid(module) => module,
        ModuleRef::External(_) => panic!("expected a Lucid module"),
    };
    let _ = module_signature(&db, project, second);
    let executed: Vec<_> = db
        .take_event_log()
        .into_iter()
        .map(|(ingredient, key)| (db.ingredient_debug_name(ingredient).to_string(), key))
        .collect();

    assert!(
        executed
            .iter()
            .all(|(name, key)| { !(name.contains("module_signature") && key == &signature_key) }),
        "module signature re-executed: {executed:#?}"
    );
}

#[test]
fn editing_module_a_body_does_not_reexecute_module_b_check() {
    let mut db = AnalysisDatabase::default();
    let module_a = SourceFile::new(
        &db,
        alchitry_diagnostics::FileId(0),
        PathBuf::from("a.luc"),
        "module a () {\n    sig value[8]\n    always { value = 8d1 }\n}\n".to_owned(),
    );
    let module_b = SourceFile::new(
        &db,
        alchitry_diagnostics::FileId(1),
        PathBuf::from("b.luc"),
        "module b () {\n    a instanceA ()\n    sig result[8]\n}\n".to_owned(),
    );
    let project = Project::new(&db, vec![module_a, module_b], Vec::new(), Vec::new(), None);

    let target_key = {
        let index = project_index(&db, project);
        let ModuleRef::Lucid(b) = index.module("b").unwrap() else {
            panic!("expected a Lucid module")
        };
        let env = *default_env(&db, project, b);
        db.start_event_log();
        let _ = check_module(&db, project, b, env);
        db.take_event_log()
            .into_iter()
            .find_map(|(ingredient, key)| {
                db.ingredient_debug_name(ingredient)
                    .contains("check_module")
                    .then_some(key)
            })
            .expect("module B check ran while priming")
    };

    module_a
        .set_text(&mut db)
        .to("module a () {\n    sig value[8]\n    always { value = 8d2 }\n}\n".to_owned());
    let index = project_index(&db, project);
    let ModuleRef::Lucid(b) = index.module("b").unwrap() else {
        panic!("expected a Lucid module")
    };
    let env = *default_env(&db, project, b);
    db.start_event_log();
    let _ = check_module(&db, project, b, env);
    let executed = db.take_event_log();

    assert!(
        executed.iter().all(|(ingredient, key)| {
            !db.ingredient_debug_name(*ingredient)
                .contains("check_module")
                || *key != target_key
        }),
        "module B body check re-executed: {executed:#?}"
    );
}
