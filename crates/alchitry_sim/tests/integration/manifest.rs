use std::{collections::BTreeMap, path::PathBuf};

use alchitry_project::{FileRole, Workspace};
use alchitry_sim::{ManifestBuilder, Simulator, TestRef, stage};
use alchitry_toolchain::Toolchain;

fn toolchain() -> Option<Toolchain> {
    match Toolchain::locate() {
        Ok(toolchain) => Some(toolchain),
        Err(error) if std::env::var_os("ALCHITRY_REQUIRE_TOOLCHAIN").is_some() => {
            panic!("required toolchain is missing: {}", error.hint)
        }
        Err(_) => None,
    }
}

#[test]
fn manifest_contains_validated_target_shapes_and_round_trips_as_json() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let mut workspace = Workspace::new();
    workspace
        .upsert_file(
            "counter.luc",
            "module counter #(SIZE = 8d4) (input data[SIZE], output value[SIZE]) {\n    always {\n        value = data\n    }\n}\n",
            FileRole::Source,
        )
        .unwrap();
    workspace.set_top(Some("counter".to_owned()));
    let diagnostics = workspace.diagnostics();
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
        "{diagnostics:#?}"
    );
    let output = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("target")
        .join(format!("sim-manifest-test-{}", std::process::id()));
    let staged = stage(&mut workspace, &output).unwrap();
    let mut builder = ManifestBuilder::new(&staged, &toolchain, output.join("out")).unwrap();
    let params = BTreeMap::from([("SIZE".to_owned(), serde_json::json!(4))]);
    let tests = vec![TestRef {
        file: PathBuf::from("tests/test_counter.py"),
        module: "test_counter".to_owned(),
        name: "increments".to_owned(),
    }];

    let target = builder
        .target(&mut workspace, "counter", &params, Simulator::Icarus, tests)
        .unwrap();
    assert_eq!(target.module, "counter");
    assert_eq!(target.parameters["SIZE"], "32'd4");
    assert_eq!(target.ports.len(), 2);
    assert_eq!(target.ports[0].bits, 4);
    assert!(matches!(target.ports[0].layout, alchitry_sim::Layout::Bits));

    let manifest = builder.into_manifest();
    let json = serde_json::to_string(&manifest).unwrap();
    let decoded: alchitry_sim::SimManifest = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, manifest);
    std::fs::remove_dir_all(output).unwrap();
}

#[test]
fn manifest_rejects_non_integer_parameters_before_building_target() {
    let Some(toolchain) = toolchain() else {
        return;
    };
    let mut workspace = Workspace::new();
    workspace
        .upsert_file(
            "counter.luc",
            "module counter #(SIZE = 8d4) (input data[SIZE]) {}\n",
            FileRole::Source,
        )
        .unwrap();
    workspace.set_top(Some("counter".to_owned()));
    let output = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("target")
        .join(format!("sim-manifest-param-test-{}", std::process::id()));
    let staged = stage(&mut workspace, &output).unwrap();
    let mut builder = ManifestBuilder::new(&staged, &toolchain, output.join("out")).unwrap();
    let params = BTreeMap::from([("SIZE".to_owned(), serde_json::json!(1.5))]);

    let error = builder
        .target(
            &mut workspace,
            "counter",
            &params,
            Simulator::Icarus,
            Vec::new(),
        )
        .unwrap_err();

    assert!(error.to_string().contains("must be an integer"));
    std::fs::remove_dir_all(output).unwrap();
}
