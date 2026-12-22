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

#[test]
fn sim_target_supports_lucid_overrides_sv_and_unknown_module_error() {
    use lucid_analysis::value::{BitList, Value};

    let mut workspace = Workspace::new();
    workspace
        .upsert_file(
            "src/counter.luc",
            "module counter #(WIDTH = 4) (input clk, output out[WIDTH]) {\n    always { out = 0 }\n}\n",
            FileRole::Source,
        )
        .unwrap();
    workspace
        .upsert_file(
            "rtl/sv_mod.sv",
            "module sv_mod(input logic a, output logic [3:0] b); assign b = {4{a}}; endmodule\n",
            FileRole::Source,
        )
        .unwrap();

    let default_target = workspace.sim_target("counter", &[]).unwrap();
    assert_eq!(default_target.sv_module, "counter");
    assert_eq!(default_target.interface.ports.len(), 2);

    let overridden = workspace
        .sim_target(
            "counter",
            &[(
                "WIDTH".to_owned(),
                Value::Bits(BitList::from_decimal_digits("8", 8, false).unwrap()),
            )],
        )
        .unwrap();
    let out_port = overridden
        .interface
        .ports
        .iter()
        .find(|p| p.name == "out")
        .unwrap();
    assert_eq!(out_port.width, lucid_analysis::value::Width::Bits(8));

    let sv_target = workspace.sim_target("sv_mod", &[]).unwrap();
    assert_eq!(sv_target.sv_module, "sv_mod");
    assert_eq!(sv_target.interface.ports.len(), 2);

    assert!(workspace.sim_target("does_not_exist", &[]).is_err());
}

#[test]
fn top_inout_ports_and_top_interface_handle_lucid_sv_and_no_top() {
    let mut workspace = Workspace::new();
    workspace
        .upsert_file(
            "src/luc_top.luc",
            "module luc_top (input clk, inout sda, output led) {\n    always { led = clk }\n}\n",
            FileRole::Source,
        )
        .unwrap();
    workspace
        .upsert_file(
            "rtl/sv_top.sv",
            "module sv_top (input logic clk, inout wire dq, output logic y); assign y = clk; endmodule\n",
            FileRole::Source,
        )
        .unwrap();

    assert!(workspace.top_inout_ports().is_empty());
    assert!(workspace.top_interface().is_none());

    workspace.set_top(Some("luc_top".to_owned()));
    assert_eq!(workspace.top_inout_ports(), ["sda"]);
    assert_eq!(workspace.top_interface().unwrap().interface.name, "luc_top");

    workspace.set_top(Some("sv_top".to_owned()));
    assert_eq!(workspace.top_inout_ports(), ["dq"]);
    assert_eq!(workspace.top_interface().unwrap().interface.name, "sv_top");
}

#[test]
fn instantiated_modules_and_sv_module_names_index_lucid_and_sv_without_primitives() {
    use alchitry_boards::Board;

    let mut workspace = Workspace::new();
    workspace.set_board(Some(Board::Au));
    let luc = workspace
        .upsert_file(
            "src/top.luc",
            "module child () {}\nmodule top () {\n    child c()\n}\n",
            FileRole::Source,
        )
        .unwrap();
    let sv = workspace
        .upsert_file(
            "rtl/wrapper.sv",
            "module sub; endmodule\nmodule wrapper; sub u(); endmodule\n",
            FileRole::Source,
        )
        .unwrap();

    let sv_names = workspace.sv_module_names(sv);
    assert_eq!(sv_names, ["sub", "wrapper"]);

    let instances = workspace.instantiated_modules();
    assert!(
        instances
            .iter()
            .any(|(name, file, _)| name == "child" && *file == luc),
        "{instances:#?}"
    );
    assert!(
        instances
            .iter()
            .any(|(name, file, _)| name == "sub" && *file == sv),
        "{instances:#?}"
    );
    assert!(instances.iter().all(|(_, file, _)| {
        workspace
            .file(*file)
            .is_some_and(|f| f.role != FileRole::Primitive)
    }));
}

#[test]
fn translate_and_effective_bitstream_xdc_work_on_workspace() {
    use alchitry_boards::Board;

    let mut workspace = Workspace::new();
    workspace
        .upsert_file(
            "src/top.luc",
            "module top (input a, output b) {\n    always { b = a }\n}\n",
            FileRole::Source,
        )
        .unwrap();
    workspace.set_top(Some("top".to_owned()));
    let _ = workspace.diagnostics();

    let translated = workspace.translate();
    assert!(
        translated
            .files
            .iter()
            .any(|f| f.text.contains("module top"))
    );
    let translated_with = workspace.translate_with(&lucid_sv::TranslateOptions::default());
    assert_eq!(translated.files.len(), translated_with.files.len());

    assert_eq!(workspace.effective_bitstream_xdc(), None);
    workspace.set_board(Some(Board::Au));
    let default_xdc = workspace.effective_bitstream_xdc().unwrap();
    assert!(!default_xdc.is_empty());

    workspace.set_bitstream_xdc(Some("# custom\n".to_owned()));
    assert_eq!(workspace.bitstream_xdc(), Some("# custom\n"));
    assert_eq!(
        workspace.effective_bitstream_xdc().as_deref(),
        Some("# custom\n")
    );
}

#[test]
fn format_reports_errors_for_unsupported_files_and_missing_ids() {
    let mut workspace = Workspace::new();
    let py = workspace
        .upsert_file("tests/t.py", "x = 1\n", FileRole::Test)
        .unwrap();
    let alp = workspace
        .upsert_file("proj.alp", "{}\n", FileRole::Source)
        .unwrap();
    let xci = workspace
        .upsert_file("ip/core.xci", "{}\n", FileRole::IpCore)
        .unwrap();
    let svh = workspace
        .upsert_file(
            "rtl/defs.svh",
            "typedef logic[7:0] byte_t;\n",
            FileRole::Extern,
        )
        .unwrap();
    let xdc = workspace
        .upsert_file(
            "pins.xdc",
            "set_property PACKAGE_PIN A1 [get_ports a]\n",
            FileRole::Source,
        )
        .unwrap();

    assert!(workspace.format(py).unwrap_err().contains("Python"));
    assert!(workspace.format(alp).unwrap_err().contains("read-only"));
    assert!(workspace.format(xci).unwrap_err().contains("read-only"));
    assert!(workspace.format(xdc).unwrap_err().contains("no formatter"));
    assert!(workspace.format(svh).unwrap().contains("byte_t"));
    assert!(
        workspace
            .format(FileId(9999))
            .unwrap_err()
            .contains("not in this workspace")
    );
}

#[test]
fn rename_rejects_non_symbol_ip_core_and_invalid_acf_identifiers() {
    use text_size::TextSize;

    let mut workspace = Workspace::new();
    let top_text = "module top (input clk) {}\n";
    let top = workspace
        .upsert_file("top.luc", top_text, FileRole::Source)
        .unwrap();
    let acf = workspace
        .upsert_file("pins.acf", "pin clk C11;\n", FileRole::Source)
        .unwrap();
    let ip_core_sv = workspace
        .upsert_file(
            "ip/core.sv",
            "module core_mod; endmodule\n",
            FileRole::IpCore,
        )
        .unwrap();
    workspace.set_top(Some("top".to_owned()));

    // Non-symbol position (keyword `module`).
    assert!(
        workspace
            .rename(top, TextSize::from(0), "other")
            .unwrap_err()
            .contains("no renameable symbol")
    );
    // IpCore file is not indexed / cannot be renamed.
    assert!(
        workspace
            .rename(ip_core_sv, TextSize::from(8), "new_core")
            .is_err()
    );
    // Invalid ACF identifier (`pin` keyword and digit-prefixed name).
    let acf_clk = TextSize::from("pin ".len() as u32);
    assert!(
        workspace
            .rename(acf, acf_clk, "pin")
            .unwrap_err()
            .contains("not a valid identifier")
    );
    assert!(
        workspace
            .rename(acf, acf_clk, "1bad")
            .unwrap_err()
            .contains("not a valid identifier")
    );
}
