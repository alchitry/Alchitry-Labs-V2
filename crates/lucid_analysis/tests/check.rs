use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use lucid_analysis::{
    AnalysisDatabase, ModuleRef, Project, Scope, SourceFile, check_module, default_env,
    project_diagnostics, project_index,
};
use lucid_syntax::{ast, parse};

fn diagnostics(source: &str) -> Vec<alchitry_diagnostics::Diagnostic> {
    let parsed = parse(source);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    let db = AnalysisDatabase::default();
    let file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("check.luc"),
        source.to_owned(),
    );
    project_diagnostics(
        &db,
        Project::new(&db, vec![file], Vec::new(), Vec::new(), None),
    )
}

#[test]
fn declarations_check_constantness_widths_duplicates_and_read_only_writes() {
    let output = diagnostics(
        "module checks (input ready) {\n    sig narrow[4] = 8d31\n    sig duplicate[1]\n    sig duplicate[1]\n    const VALUE = ready\n    always {\n        ready = 1\n    }\n}\n",
    );
    let codes: Vec<_> = output.iter().map(|diagnostic| diagnostic.code).collect();
    assert!(codes.contains(&"L0205"), "{output:#?}");
    assert!(codes.contains(&"L0202"), "{output:#?}");
    assert!(codes.contains(&"L0302"), "{output:#?}");
    assert!(codes.contains(&"L0303"), "{output:#?}");
    assert!(
        output
            .iter()
            .all(|diagnostic| diagnostic.origin == alchitry_diagnostics::Origin::LucidSemantic)
    );
}

#[test]
fn always_statements_validate_bounds_if_case_and_repeat() {
    let output = diagnostics(
        "module statements () {\n    sig data[4]\n    sig outputValue\n    always {\n        data[8] = 1\n        if ({1b0}) {\n            outputValue = 1\n        }\n        case (data) {\n            8d1: outputValue = 1\n            8d1: outputValue = 0\n        }\n        repeat(1, 2, 3, 4, 5) {\n            outputValue = 0\n        }\n    }\n}\n",
    );
    let codes: Vec<_> = output.iter().map(|diagnostic| diagnostic.code).collect();
    assert!(codes.contains(&"L0203"), "{output:#?}");
    assert!(codes.contains(&"L0201"), "{output:#?}");
    assert!(codes.contains(&"L0304"), "{output:#?}");
    assert!(
        output
            .iter()
            .any(|diagnostic| diagnostic.message.contains("Duplicate case")),
        "{output:#?}"
    );
}

#[test]
fn unresolved_body_signals_are_reported_without_width_cascades() {
    let db = AnalysisDatabase::default();
    let source = "module unresolved () {\n    sig result[8]\n    always {\n        result = missing + 1\n    }\n}\n";
    let parsed = parse(source);
    let module_ast = parsed
        .tree()
        .items()
        .find_map(|item| match item {
            ast::Item::Module(module) => Some(module),
            _ => None,
        })
        .unwrap();
    let body = module_ast.body().unwrap();
    let always = body
        .stats()
        .find_map(|stat| match stat {
            ast::Stat::Always(always) => Some(always),
            _ => None,
        })
        .unwrap();
    let assign = always
        .block()
        .unwrap()
        .statements()
        .find_map(|stat| match stat {
            ast::AlwaysStat::Assign(assign) => Some(assign),
            _ => None,
        })
        .unwrap();
    let mut evaluator_diagnostics = Vec::new();
    let scope = Scope::default();
    let right = assign.value().unwrap();
    let signal = right
        .syntax()
        .descendants()
        .find_map(ast::Signal::cast)
        .expect("right-hand expression contains the missing signal");
    assert_eq!(signal.names().next().unwrap().text(), "missing");
    let _ = lucid_analysis::eval::evaluate(&right, &scope, &mut evaluator_diagnostics);
    assert_eq!(evaluator_diagnostics.len(), 1, "{evaluator_diagnostics:#?}");
    let file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("check.luc"),
        source.to_owned(),
    );
    let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);
    let index = project_index(&db, project);
    let ModuleRef::Lucid(module) = index.module("unresolved").unwrap() else {
        panic!("expected a Lucid module")
    };
    let env = default_env(&db, project, module);
    let facts = check_module(&db, project, module, *env);
    assert_eq!(facts.writes.len(), 1, "{facts:#?}");
    let output = project_diagnostics(&db, project);
    assert_eq!(
        output
            .iter()
            .filter(|diagnostic| diagnostic.code == "L0110")
            .count(),
        1,
        "{output:#?}"
    );
    assert!(!output.iter().any(|diagnostic| diagnostic.code == "L0201"));
}

#[test]
fn repeat_loop_indices_cover_the_declared_dff_array_range() {
    let output = diagnostics(
        "module pipeline #(DEPTH ~ 3: DEPTH > 0) (input clk) {\n    .clk(clk) {\n        dff pipe[DEPTH]\n    }\n    always {\n        repeat(i, DEPTH-1) {\n            pipe.d[i+1] = pipe.q[i]\n        }\n    }\n}\n",
    );
    assert!(
        !output.iter().any(|diagnostic| diagnostic.code == "L0203"),
        "{output:#?}"
    );
}
