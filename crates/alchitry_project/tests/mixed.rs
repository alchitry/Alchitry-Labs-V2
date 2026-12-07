use std::path::Path;

use alchitry_diagnostics::{FileId, Origin};
use alchitry_project::{FileRole, Workspace};

fn workspace_with_lucid_and_sv(lucid: &str, sv: &str) -> (Workspace, FileId, FileId) {
    let mut workspace = Workspace::new();
    workspace.set_lint_enabled(false);
    let lucid_file = workspace
        .upsert_file("src/top.luc", lucid, FileRole::Source)
        .unwrap();
    let sv_file = workspace
        .upsert_file("rtl/vendor.sv", sv, FileRole::Source)
        .unwrap();
    (workspace, lucid_file, sv_file)
}

#[test]
fn lucid_instances_use_sv_ports_for_width_and_unknown_port_diagnostics() {
    let (mut workspace, _, _) = workspace_with_lucid_and_sv(
        "module top (input data[4], input ready) {\n    vendor_core core (.data(data), .ready(ready), .missing(ready))\n}\n",
        "module vendor_core(input logic [7:0] data [0:1], input logic ready); endmodule\n",
    );

    let diagnostics = workspace.diagnostics();

    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0201"),
        "{diagnostics:#?}"
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0405"),
        "{diagnostics:#?}"
    );
}

#[test]
fn parameter_dependent_sv_width_is_tolerated_by_lucid_connections() {
    let (mut workspace, _, _) = workspace_with_lucid_and_sv(
        "module top (input data[4]) {\n    vendor_core core (.data(data))\n}\n",
        "module vendor_core #(parameter WIDTH = 8) (input logic [WIDTH-1:0] data); endmodule\n",
    );

    let diagnostics = workspace.diagnostics();

    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "L0201"),
        "{diagnostics:#?}"
    );
}

#[test]
fn sv_localparams_are_not_exposed_as_lucid_instance_parameters() {
    let (mut workspace, _, _) = workspace_with_lucid_and_sv(
        "module top () {\n    vendor_core core (#STRIDE(2))\n}\n",
        "module vendor_core #(parameter WIDTH = 8, localparam STRIDE = 2) (); endmodule\n",
    );

    let diagnostics = workspace.diagnostics();

    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "L0403"),
        "{diagnostics:#?}"
    );
}

#[test]
fn duplicate_module_across_languages_points_at_the_sv_declaration() {
    let (mut workspace, lucid_file, sv_file) =
        workspace_with_lucid_and_sv("module shared () {}\n", "module shared; endmodule\n");

    let diagnostics = workspace.diagnostics();
    let duplicate = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "L0101")
        .expect("duplicate module diagnostic");

    assert_eq!(duplicate.file, sv_file);
    assert_eq!(duplicate.labels.len(), 1);
    assert_eq!(duplicate.labels[0].file, lucid_file);
    assert!(!duplicate.range.is_empty());
}

#[test]
fn sv_instantiations_of_lucid_modules_are_not_reported_as_unknown() {
    let (mut workspace, _, _) = workspace_with_lucid_and_sv(
        "module lucid_child () {}\n",
        "module sv_top; lucid_child instance_name(); endmodule\n",
    );

    let diagnostics = workspace.diagnostics();

    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "unknown-definition"),
        "{diagnostics:#?}"
    );
}

#[test]
fn unified_stream_sorts_diagnostics_from_lucid_and_systemverilog() {
    let mut workspace = Workspace::new();
    workspace.set_lint_enabled(false);
    workspace
        .upsert_file("a.luc", "module broken ( {\n", FileRole::Source)
        .unwrap();
    workspace
        .upsert_file("b.sv", "module broken(", FileRole::Source)
        .unwrap();

    let diagnostics = workspace.diagnostics();
    let origins: Vec<_> = diagnostics
        .iter()
        .map(|diagnostic| diagnostic.origin)
        .collect();
    let paths: Vec<_> = diagnostics
        .iter()
        .map(|diagnostic| {
            workspace
                .file(diagnostic.file)
                .map(|file| file.path.as_path())
        })
        .collect();

    assert!(origins.contains(&Origin::LucidSyntax), "{diagnostics:#?}");
    assert!(origins.contains(&Origin::SystemVerilog), "{diagnostics:#?}");
    assert!(paths.windows(2).all(|pair| {
        pair[0]
            .zip(pair[1])
            .is_some_and(|(left, right)| left <= right)
    }));
}

#[test]
fn editing_sv_refreshes_the_external_interface_and_lucid_diagnostics() {
    let (mut workspace, _, sv_file) = workspace_with_lucid_and_sv(
        "module top (input data[4]) {\n    vendor_core core (.data(data))\n}\n",
        "module vendor_core(input logic [7:0] data [0:1]); endmodule\n",
    );
    let first = workspace.diagnostics();
    assert!(first.iter().any(|diagnostic| diagnostic.code == "L0201"));

    let updated = workspace
        .upsert_file(
            "rtl/vendor.sv",
            "module vendor_core(input logic [3:0] data); endmodule\n",
            FileRole::Source,
        )
        .unwrap();
    assert_eq!(updated, sv_file);
    let second = workspace.diagnostics();

    assert!(
        second.iter().all(|diagnostic| diagnostic.code != "L0201"),
        "{second:#?}"
    );
}

#[test]
fn workspace_rejects_unsupported_extensions_and_removes_files_by_path() {
    let mut workspace = Workspace::new();
    assert!(
        workspace
            .upsert_file("src/top.txt", "text", FileRole::Source)
            .is_err()
    );
    let file = workspace
        .upsert_file("src/top.luc", "module top () {}", FileRole::Source)
        .unwrap();

    assert_eq!(workspace.remove_file(Path::new("src/top.luc")), Some(file));
    assert!(workspace.file(file).is_none());
}
