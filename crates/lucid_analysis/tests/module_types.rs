use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use lucid_analysis::{
    AnalysisDatabase, ModuleRef, Project, SignalKind, SourceFile, module_types, project_index,
    value::{Constness, Width},
};

#[test]
fn module_types_records_generic_params_declarations_and_nested_expressions() {
    let db = AnalysisDatabase::default();
    let text = "module typed #(WIDTH = 8) (input a[WIDTH], output out[WIDTH]) {\n    sig local[WIDTH] = a\n    always {\n        repeat(i, WIDTH) {\n            out[i] = local[i]\n        }\n    }\n}\n";
    let source = SourceFile::new(
        &db,
        FileId(9),
        PathBuf::from("src/typed.luc"),
        text.to_owned(),
    );
    let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);
    let module = project_index(&db, project)
        .modules
        .iter()
        .find(|(name, _)| name == "typed")
        .and_then(|(_, module)| match module {
            ModuleRef::Lucid(module) => Some(*module),
            ModuleRef::External(_) => None,
        })
        .unwrap();

    let types = module_types(&db, project, module);

    assert_eq!(types.module, "typed");
    assert_eq!(types.params.len(), 1);
    assert_eq!(types.params[0].0, "WIDTH");
    assert_eq!(types.params[0].1.constness, Constness::Fixed);
    assert_eq!(types.params[0].1.width(), Width::Unknown);
    assert!(
        types.declarations.iter().any(|declaration| {
            declaration.name == "i"
                && declaration.kind == SignalKind::Temporary
                && declaration.width == Width::Bits(32)
                && !declaration.signed
        }),
        "{types:#?}"
    );
    assert!(types.declarations.iter().any(|declaration| {
        declaration.name == "local" && declaration.width == Width::UnknownBits
    }));
    assert!(types.expressions.len() >= 5);
    assert!(types.expressions.iter().all(|expression| {
        expression.start <= expression.end && expression.end as usize <= text.len()
    }));
}
