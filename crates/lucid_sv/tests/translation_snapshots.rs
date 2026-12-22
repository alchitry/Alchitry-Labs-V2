use std::{fs, path::PathBuf, process::Command};

use alchitry_diagnostics::{FileId, Severity};
use lucid_analysis::{AnalysisDatabase, Project, SourceFile, project_diagnostics};
use sv_adapter::{SvOptions, SvSource, analyze};

fn translate_fixture(name: &str) -> String {
    let path = path_of(name);
    let text = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
    let db = AnalysisDatabase::default();
    let source = SourceFile::new(&db, FileId(1), path, text);
    let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

    let lucid_errors: Vec<_> = project_diagnostics(&db, project)
        .into_iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect();
    assert!(
        lucid_errors.is_empty(),
        "{name}.luc is invalid Lucid: {lucid_errors:#?}"
    );

    let translation = lucid_sv::translate(&db, project);
    assert!(
        translation.diagnostics.is_empty(),
        "{name}: translator diagnostics {:#?}",
        translation.diagnostics
    );

    let sources: Vec<_> = translation
        .files
        .iter()
        .enumerate()
        .map(|(index, file)| SvSource {
            file: FileId(index as u32 + 10),
            path: PathBuf::from(&file.name),
            text: file.text.clone(),
        })
        .collect();
    let analysis = analyze(&sources, &[], &SvOptions::default());
    let errors: Vec<_> = analysis
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "{name}: astli errors {errors:#?}");
    assert_slang_accepts(name, &translation.files);

    translation
        .files
        .iter()
        .map(|file| format!("// ---- {} ----\n{}", file.name, file.text))
        .collect::<Vec<_>>()
        .join("\n")
}

fn path_of(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("test_data/translate")
        .join(format!("{name}.luc"))
}

/// An independent compile check, skipped when slang is not installed.
fn assert_slang_accepts(name: &str, files: &[lucid_sv::SvFile]) {
    if !Command::new("slang")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        eprintln!("slang is not installed; skipping the slang check for {name}");
        return;
    }
    let directory =
        std::env::temp_dir().join(format!("lucid_sv_snapshot_{}_{name}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let paths: Vec<_> = files
        .iter()
        .map(|file| {
            let path = directory.join(&file.name);
            fs::write(&path, &file.text).unwrap();
            path
        })
        .collect();
    let output = Command::new("slang")
        .args(["-q", "--timescale", "1ns/1ps"])
        .args(&paths)
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&directory);
    let messages = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success() && !messages.contains("error:"),
        "{name}: slang rejected the translation:\n{messages}"
    );
}

macro_rules! snapshot_fixture {
    ($test:ident, $fixture:literal) => {
        #[test]
        fn $test() {
            insta::assert_snapshot!($fixture, translate_fixture($fixture));
        }
    };
}

snapshot_fixture!(
    instances_declare_parameters_nets_and_connections,
    "instances"
);
snapshot_fixture!(
    instance_arrays_use_generate_loops_and_per_instance_values,
    "instance_array"
);
snapshot_fixture!(dffs_default_d_and_group_sequential_blocks, "dff");
snapshot_fixture!(
    arrays_are_fully_packed_and_index_from_the_last_element,
    "arrays"
);
snapshot_fixture!(
    expression_widths_translate_without_width_model_gaps,
    "widths"
);
snapshot_fixture!(statements_globals_and_local_signals_translate, "statements");
