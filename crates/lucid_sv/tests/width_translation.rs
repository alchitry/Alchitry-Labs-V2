use std::path::PathBuf;

use alchitry_diagnostics::{FileId, Severity};
use lucid_analysis::{AnalysisDatabase, Project, SourceFile};
use sv_adapter::{SvOptions, SvSource, analyze};

const SOURCE: &str = r#"
module width_probe #(CLK_FREQ = 100, ENTRIES = 4, WIDTH = 8) () {
    sig by_div[$clog2(CLK_FREQ / 4)]
    sig by_cond[ENTRIES > 1 ? $clog2(ENTRIES) : 1]
    sig by_concat[c{1, WIDTHx{1b0}}]
}
"#;

#[test]
fn non_wexpr_declaration_widths_fall_back_to_translated_sv_expressions() {
    let db = AnalysisDatabase::default();
    let file = SourceFile::new(
        &db,
        FileId(1),
        PathBuf::from("widths.luc"),
        SOURCE.to_owned(),
    );
    let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);
    let translation = lucid_sv::translate(&db, project);
    let errors: Vec<_> = translation
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "translator errors: {errors:#?}");

    let sv_file = translation
        .files
        .iter()
        .find(|file| file.name.ends_with("width_probe.sv"))
        .expect("translated module");
    assert!(sv_file.text.contains("$clog2"), "{}", sv_file.text);
    assert!(sv_file.text.contains("?"), "{}", sv_file.text);
    assert!(sv_file.text.contains('{'), "{}", sv_file.text);

    let source = SvSource {
        file: FileId(2),
        path: PathBuf::from(&sv_file.name),
        text: sv_file.text.clone(),
    };
    let analysis = analyze(&[source], &[], &SvOptions::default());
    let errors: Vec<_> = analysis
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect();
    assert!(
        errors.is_empty(),
        "translated SystemVerilog errors: {errors:#?}"
    );
}
