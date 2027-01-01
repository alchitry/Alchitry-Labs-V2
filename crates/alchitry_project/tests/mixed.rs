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

#[test]
fn sv_instantiating_lucid_module_checks_ports_params_widths_and_refreshes_on_edit() {
    let mut workspace = Workspace::new();
    let lucid = r#"
module lucid_counter #(WIDTH = 8, REQUIRED) (
    input clk,
    input data[WIDTH],
    output out[4]
) {
    always {
        out = data[3:0]
    }
}
"#;
    let sv = r#"
module sv_top (
    input logic        clk,
    input logic [15:0] wide_data,
    output logic [3:0] result
);
    lucid_counter #(.WIDTH(8), .NO_SUCH_PARAM(1)) u_bad (
        .clk(clk),
        .data(wide_data),
        .bogus_port(clk),
        .out(result)
    );
    lucid_counter #(.WIDTH(8), .REQUIRED(1)) u_missing_input (
        .data(wide_data[7:0]),
        .out()
    );
endmodule
"#;
    workspace
        .upsert_file("src/lucid_counter.luc", lucid, FileRole::Source)
        .unwrap();
    let sv_file = workspace
        .upsert_file("rtl/sv_top.sv", sv, FileRole::Source)
        .unwrap();
    workspace.set_top(Some("sv_top".to_owned()));

    let diagnostics = workspace.diagnostics();
    let sv_codes: Vec<&str> = diagnostics
        .iter()
        .filter(|d| d.file == sv_file)
        .map(|d| d.code)
        .collect();
    for expected in [
        "unknown-port",
        "unknown-parameter",
        "unset-parameter",
        "unconnected-input",
        "width-trunc",
    ] {
        assert!(
            sv_codes.contains(&expected),
            "expected `{expected}` on sv_top.sv, got: {diagnostics:#?}"
        );
    }
    assert!(
        !sv_codes.contains(&"unknown-definition"),
        "lucid_counter should be resolved via synthetic stub: {diagnostics:#?}"
    );

    // Fix SV call site and verify editing Lucid module ports invalidates stubs and updates diagnostics.
    workspace
        .upsert_file(
            "rtl/sv_top.sv",
            "module sv_top(input logic clk, input logic [7:0] d, output logic [3:0] out);\n\
             lucid_counter #(.WIDTH(8), .REQUIRED(1)) u_ok(.clk(clk), .data(d), .out(out));\n\
             endmodule\n",
            FileRole::Source,
        )
        .unwrap();
    let clean = workspace.diagnostics();
    assert!(
        clean
            .iter()
            .filter(|d| d.file == sv_file && d.severity == alchitry_diagnostics::Severity::Error)
            .count()
            == 0,
        "expected zero SV errors after fixing instantiation: {clean:#?}"
    );

    // Rename `data` port in Lucid -> SV instantiation must immediately report `unknown-port`.
    workspace
        .upsert_file(
            "src/lucid_counter.luc",
            "module lucid_counter #(WIDTH = 8, REQUIRED) (input clk, input payload[WIDTH], output out[4]) {\n\
             always { out = payload[3:0] }\n}\n",
            FileRole::Source,
        )
        .unwrap();
    let after_lucid_edit = workspace.diagnostics();
    assert!(
        after_lucid_edit
            .iter()
            .any(|d| d.file == sv_file && d.code == "unknown-port"),
        "editing Lucid ports should refresh SV diagnostics: {after_lucid_edit:#?}"
    );
}

#[test]
fn sv_can_import_lucid_globals_package_and_validate_members() {
    let mut workspace = Workspace::new();
    workspace
        .upsert_file(
            "src/defs.luc",
            "global Defs {\n\
                 const MASK = 8hAA\n\
                 enum Mode { IDLE, ACTIVE }\n\
                 struct packet { addr[8], valid }\n\
             }\n",
            FileRole::Source,
        )
        .unwrap();
    let sv_file = workspace
        .upsert_file(
            "rtl/use_globals.sv",
            "module use_globals import lucid_globals::*; (\n\
                 output logic [7:0] mask_out,\n\
                 output logic       mode_out,\n\
                 output T_Defs_packet pkt_out\n\
             );\n\
                 assign mask_out = G_Defs_MASK;\n\
                 assign mode_out = G_Defs_Mode_ACTIVE;\n\
                 assign pkt_out = '{addr: G_Defs_MASK, valid: 1'b1};\n\
             endmodule\n",
            FileRole::Source,
        )
        .unwrap();
    workspace.set_top(Some("use_globals".to_owned()));

    let diags = workspace.diagnostics();
    let sv_errors: Vec<_> = diags
        .iter()
        .filter(|d| d.file == sv_file && d.severity == alchitry_diagnostics::Severity::Error)
        .collect();
    assert!(sv_errors.is_empty(), "{sv_errors:#?}");

    // Referencing a nonexistent item in lucid_globals reports `not-in-package`.
    workspace
        .upsert_file(
            "rtl/use_globals.sv",
            "module use_globals (output logic [7:0] out);\n\
                 assign out = lucid_globals::NO_SUCH_GLOBAL;\n\
             endmodule\n",
            FileRole::Source,
        )
        .unwrap();
    let bad = workspace.diagnostics();
    assert!(
        bad.iter()
            .any(|d| d.file == sv_file && d.code == "not-in-package"),
        "expected not-in-package for missing lucid_globals member: {bad:#?}"
    );
}

#[test]
fn sv_definition_supports_end_of_token_includes_macros_and_accurate_rename_labels() {
    use text_size::TextSize;

    let mut workspace = Workspace::new();
    let header_text = "`define MY_WIDTH 8\n";
    let pkg_text = "`include \"defs.svh\"\n\
                    package my_pkg;\n\
                    typedef struct packed { logic [`MY_WIDTH-1:0] data; } item_t;\n\
                    endpackage\n";
    let top_text = "`include \"defs.svh\"\n\
                    module top(output logic [`MY_WIDTH-1:0] out);\n\
                        import my_pkg::item_t;\n\
                        item_t cur;\n\
                        assign cur.data = '0;\n\
                        assign out = cur.data;\n\
                    endmodule\n";
    let header = workspace
        .upsert_file("rtl/defs.svh", header_text, FileRole::Source)
        .unwrap();
    let pkg = workspace
        .upsert_file("rtl/my_pkg.sv", pkg_text, FileRole::Source)
        .unwrap();
    let top = workspace
        .upsert_file("rtl/top.sv", top_text, FileRole::Source)
        .unwrap();

    // Go-to-definition on `` `include "defs.svh" `` opens the header at offset 0.
    let inc_pos = TextSize::from((top_text.find("\"defs.svh\"").unwrap() + 2) as u32);
    let inc_def = workspace
        .definition(top, inc_pos)
        .expect("include goto-definition");
    assert_eq!(inc_def.file, header);
    assert_eq!(inc_def.range.start(), TextSize::from(0));
    assert!(workspace.prepare_rename(top, inc_pos).is_err());
    assert!(workspace.rename(top, inc_pos, "other.svh").is_err());

    // Go-to-definition at the END boundary of `MY_WIDTH` jumps to `` `define MY_WIDTH ``.
    // Preprocessor macros reject rename (because `` `ifdef ``/inactive branches are not indexed)
    // while still reporting accurate hover metadata.
    let macro_end = TextSize::from((top_text.find("MY_WIDTH").unwrap() + "MY_WIDTH".len()) as u32);
    let macro_def = workspace
        .definition(top, macro_end)
        .expect("macro goto-definition at end boundary");
    assert_eq!(macro_def.file, header);
    assert!(workspace.prepare_rename(top, macro_end).is_err());
    assert!(workspace.rename(top, macro_end, "NEW_WIDTH").is_err());
    let macro_hover = workspace
        .hover(
            top,
            TextSize::from(top_text.find("MY_WIDTH").unwrap() as u32),
        )
        .expect("macro hover");
    assert_eq!(macro_hover.text, "macro MY_WIDTH");

    // Go-to-definition on `cur.data` jumps to struct field in `my_pkg.sv`, and rename reports "struct member".
    let field_pos = TextSize::from((top_text.find("cur.data").unwrap() + "cur.".len()) as u32);
    let field_def = workspace
        .definition(top, field_pos)
        .expect("struct field goto-definition");
    assert_eq!(field_def.file, pkg);
    assert_eq!(
        workspace.prepare_rename(top, field_pos).unwrap().kind_label,
        "struct member"
    );

    // Package and struct rename labels reflect their actual SV kinds instead of "signal".
    let pkg_pos = TextSize::from(top_text.find("my_pkg").unwrap() as u32);
    assert_eq!(
        workspace.prepare_rename(top, pkg_pos).unwrap().kind_label,
        "package"
    );
    let struct_pos = TextSize::from(top_text.find("item_t cur").unwrap() as u32);
    assert_eq!(
        workspace
            .prepare_rename(top, struct_pos)
            .unwrap()
            .kind_label,
        "struct"
    );
}

#[test]
fn alp_loads_optional_sv_defines_and_include_dirs() {
    use alchitry_library::ComponentLibrary;

    let temp = std::env::temp_dir().join(format!("alchitry_alp_preproc_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(temp.join("source")).unwrap();
    std::fs::create_dir_all(temp.join("custom_inc")).unwrap();
    std::fs::write(
        temp.join("custom_inc/params.svh"),
        "`ifdef WIDE_BUS\n`define BUS_BITS 16\n`else\n`define BUS_BITS 4\n`endif\n",
    )
    .unwrap();
    std::fs::write(
        temp.join("source/top.sv"),
        "`include \"params.svh\"\nmodule top(output logic [`BUS_BITS-1:0] y); assign y = '0; endmodule\n",
    )
    .unwrap();

    let alp_json = r#"{
        "template": { "name": "Base", "description": "", "boards": ["Alchitry Au"] },
        "project": {
            "type": "V1.4",
            "projectName": "PreprocTest",
            "board": "Alchitry Au",
            "defines": { "WIDE_BUS": "1" },
            "includeDirs": ["custom_inc"],
            "sourceFiles": [
                { "file": { "type": "DiskFile", "path": "source/top.sv" }, "top": true }
            ]
        }
    }"#;
    let alp_path = temp.join("preproc.alp");
    std::fs::write(&alp_path, alp_json).unwrap();

    let mut workspace = Workspace::new_empty();
    let info = workspace.load_project(&alp_path, alp_json, &ComponentLibrary::default());
    assert_eq!(
        info.sv_defines,
        vec![("WIDE_BUS".to_owned(), "1".to_owned())]
    );
    assert_eq!(info.sv_include_dirs, vec![temp.join("custom_inc")]);

    let diags = workspace.diagnostics();
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| d.severity == alchitry_diagnostics::Severity::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");
    let top_ports = workspace.top_ports().expect("top ports");
    assert_eq!(
        top_ports.ports[0].width,
        alchitry_constraints::PortType::Bits(16)
    );

    let _ = std::fs::remove_dir_all(&temp);
}

#[test]
fn sv_top_module_preserves_parameterized_ports_bounds_and_invalidates_constraints() {
    let mut workspace = Workspace::new();
    workspace.set_lint_enabled(false);
    workspace.set_board(Some(alchitry_boards::Board::Au));
    let sv_top_v1 = r#"typedef struct packed {
    logic [1:0] hi;
    logic [1:0] lo;
} pair_t;

module top #(
    parameter int W = 4
) (
    output logic [W+3:4] bus,
    output logic [7:0] io_led [0:1],
    output pair_t pkt
);
    assign bus = '0;
    assign io_led = '{default: '0};
    assign pkt = '0;
endmodule
"#;
    workspace
        .upsert_file("src/top.sv", sv_top_v1, FileRole::Source)
        .unwrap();
    workspace
        .upsert_file(
            "constraint/pins.acf",
            "\
STANDARD(LVCMOS33) {
    pin bus[4] A2
    pin bus[7] A3
    pin io_led[0][0] A11
    pin io_led[1][7] A5
    pin pkt.hi[1] A6
    pin pkt.lo[0] A8
}
",
            FileRole::Source,
        )
        .unwrap();
    workspace.set_top(Some("top".to_owned()));

    let top_ports = workspace.top_ports().expect("SV top ports");
    assert!(top_ports.is_native_sv());
    assert_eq!(top_ports.get("bus").unwrap().width.bit_count(), Some(4));
    assert_eq!(top_ports.get("io_led").unwrap().width.bit_count(), Some(16));
    assert_eq!(top_ports.get("pkt").unwrap().width.bit_count(), Some(4));

    let acf_errors: Vec<_> = workspace
        .diagnostics()
        .into_iter()
        .filter(|d| {
            d.origin == Origin::Constraint && d.severity == alchitry_diagnostics::Severity::Error
        })
        .collect();
    assert!(acf_errors.is_empty(), "{acf_errors:#?}");

    let xdc = alchitry_constraints::to_xdc(&workspace.constraint_set(), &top_ports, 4);
    assert!(xdc.contains("{bus[4]}"), "{xdc}");
    assert!(xdc.contains("{bus[7]}"), "{xdc}");
    assert!(xdc.contains("{io_led[0][0]}"), "{xdc}");
    assert!(xdc.contains("{io_led[1][7]}"), "{xdc}");
    // pair_t: hi[1] is bit 3, lo[0] is bit 0.
    assert!(xdc.contains("{pkt[3]}"), "{xdc}");
    assert!(xdc.contains("{pkt[0]}"), "{xdc}");

    // Shrinking parameter default from W=4 to W=2 must invalidate cached ACF checks
    // and immediately flag bus[7] as out of bounds (valid range 4..=5).
    let sv_top_v2 = sv_top_v1.replace("parameter int W = 4", "parameter int W = 2");
    workspace
        .upsert_file("src/top.sv", sv_top_v2, FileRole::Source)
        .unwrap();
    let updated_errors: Vec<_> = workspace
        .diagnostics()
        .into_iter()
        .filter(|d| d.origin == Origin::Constraint && d.code == "C0301")
        .collect();
    assert_eq!(updated_errors.len(), 1, "{updated_errors:#?}");
    assert!(
        updated_errors[0].message.contains("4..=5"),
        "{updated_errors:#?}"
    );
}

#[test]
fn lucid_instantiating_sv_handles_unpacked_ports_inout_wire_localparam_and_non_bit_defaults() {
    let sv = r#"module sv_child #(
    parameter real GAIN = 1.5,
    parameter string MODE = "FAST",
    parameter type T = logic [3:0],
    parameter int W = 8
) (
    input  logic clk,
    input  logic [HALF-1:0] arr [0:1],
    inout  wire  [1:0] bidir,
    output T out_t
);
    localparam int HALF = W / 2;
    assign out_t = arr[0];
endmodule
"#;
    let lucid = r#"module top (
    input clk,
    input a[4],
    input b[4],
    output y[4]
) {
    sv_child u (.clk(clk))
    always {
        u.arr[0] = a
        u.arr[1] = b
        u.bidir = 2bz
        y = u.out_t
    }
}
"#;
    let (mut workspace, _, _) = workspace_with_lucid_and_sv(lucid, sv);
    workspace.set_top(Some("top".to_owned()));

    let errors: Vec<_> = workspace
        .diagnostics()
        .into_iter()
        .filter(|d| d.severity == alchitry_diagnostics::Severity::Error)
        .collect();
    assert!(
        errors.is_empty(),
        "expected no false L0402 or width errors, got: {errors:#?}"
    );

    let translation = workspace.translate();
    let top_sv = translation
        .files
        .iter()
        .find(|f| f.name == "top.sv")
        .expect("translated top.sv");
    assert!(
        top_sv.text.contains("logic [1:0][3:0] M_u_arr;")
            && top_sv.text.contains("logic [3:0] U_M_u_arr [0:1];")
            && top_sv.text.contains(".arr(U_M_u_arr)")
            && top_sv
                .text
                .contains("assign U_M_u_arr[G_M_u_arr_0] = M_u_arr[G_M_u_arr_0];"),
        "expected packed Lucid net + unpacked U_M_ bridge for SV unpacked port (and no leaked localparam HALF):\n{}",
        top_sv.text
    );
    assert!(
        top_sv.text.contains("logic [3:0] M_u_out_t;"),
        "expected default concrete width for parameter type port:\n{}",
        top_sv.text
    );
    assert!(
        top_sv.text.contains("wire [1:0] M_u_bidir;")
            && top_sv.text.contains("logic [1:0] IO_M_u_bidir;")
            && top_sv.text.contains("assign M_u_bidir = IO_M_u_bidir;")
            && top_sv.text.contains("IO_M_u_bidir = 2'bzz;"),
        "expected wire net + IO_ logic driver for external SV inout:\n{}",
        top_sv.text
    );
}

#[test]
fn sv_instantiating_lucid_reserved_keyword_module_and_port_monomorphizes_and_builds_hierarchy() {
    let lucid = r#"module byte #(
    WIDTH = 4 : WIDTH > 0
) (
    input clk,
    output logic[WIDTH]
) {
    always {
        if (WIDTH > 4) {
            logic = WIDTHx{1b1}
        } else {
            logic = 0
        }
    }
}
"#;
    let sv = r#"module top (
    input  logic clk,
    output logic [7:0] out
);
    L_byte #(.WIDTH(8)) u0 (
        .clk(clk),
        .L_logic(out)
    );
endmodule
"#;
    let (mut workspace, _, _) = workspace_with_lucid_and_sv(lucid, sv);
    workspace.set_top(Some("top".to_owned()));

    let errors: Vec<_> = workspace
        .diagnostics()
        .into_iter()
        .filter(|d| d.severity == alchitry_diagnostics::Severity::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");

    let translation = workspace.translate();
    let wrapper = translation
        .files
        .iter()
        .find(|f| f.name == "L_byte.sv")
        .expect("expected SV dispatch wrapper L_byte.sv");
    assert!(
        wrapper.text.contains("module L_byte #(") && wrapper.text.contains("L_logic"),
        "{}",
        wrapper.text
    );
    assert!(
        wrapper.text.contains("(WIDTH == 8)"),
        "expected monomorphized dispatch branch for WIDTH == 8:\n{}",
        wrapper.text
    );

    let hierarchy = workspace.design_hierarchy_with_resolved_widths();
    let root = hierarchy.root.as_ref().expect("hierarchy root");
    assert_eq!(root.module_name, "top");
    let u0 = root
        .children
        .iter()
        .find(|c| c.instance_name == "u0")
        .expect("u0 Lucid child in SV top hierarchy");
    assert_eq!(u0.module_name, "byte");
    let u0_widths = hierarchy
        .resolved_signal_widths
        .get("u0")
        .expect("resolved widths for u0");
    assert_eq!(u0_widths.get("logic").map(String::as_str), Some("[8]"));
}

#[test]
fn lucid_overriding_sv_localparam_and_param_typedef_elaborates_exact_widths() {
    let sv = r#"module sv_derived #(
    parameter int W = 8,
    localparam int HALF = W / 2
) (
    input  logic [HALF-1:0] arr [0:1],
    output logic [W-1:0] word_out
);
    assign word_out = {arr[1], arr[0]};
endmodule

module sv_typedef_child #(
    parameter int W = 8
) (
    in_word,
    out_word
);
    typedef logic [W-1:0] word_t;
    input  word_t in_word;
    output word_t out_word;
    assign out_word = ~in_word;
endmodule
"#;
    let lucid = r#"module wrap #(
    P = 8
) (
    input  a[2][P/2],
    output b[P],
    output c[P]
) {
    sv_derived u0(#W(P))
    sv_typedef_child u1(#W(P))
    always {
        u0.arr = a
        b = u0.word_out
        u1.in_word = u0.word_out
        c = u1.out_word
    }
}

module top (
    input  a[2][8],
    output b[16],
    output c[16]
) {
    wrap w(#P(16))
    always {
        w.a = a
        b = w.b
        c = w.c
    }
}
"#;
    let (mut workspace, _, _) = workspace_with_lucid_and_sv(lucid, sv);
    workspace.set_top(Some("top".to_owned()));

    let errors: Vec<_> = workspace
        .diagnostics()
        .into_iter()
        .filter(|d| d.severity == alchitry_diagnostics::Severity::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");

    let translation = workspace.translate();
    assert!(
        translation.diagnostics.is_empty(),
        "expected clean translation, got: {:#?}",
        translation.diagnostics
    );
    let wrap_sv = translation
        .files
        .iter()
        .find(|f| f.name.starts_with("wrap") && f.name.ends_with(".sv"))
        .expect("translated wrap SV file");
    assert!(
        wrap_sv.text.contains("logic [1:0][7:0] M_u0_arr;")
            && wrap_sv.text.contains("logic [7:0] U_M_u0_arr [0:1];")
            && wrap_sv.text.contains(".arr(U_M_u0_arr)")
            && wrap_sv
                .text
                .contains("assign U_M_u0_arr[G_M_u0_arr_0] = M_u0_arr[G_M_u0_arr_0];"),
        "expected overridden HALF=8 packed+unpacked bridge for arr:\n{}",
        wrap_sv.text
    );
    assert!(
        wrap_sv.text.contains("logic [15:0] M_u1_in_word;")
            && wrap_sv.text.contains("logic [15:0] M_u1_out_word;"),
        "expected overridden W=16 net widths for typedef ports:\n{}",
        wrap_sv.text
    );
}

#[test]
fn lucid_instantiating_sv_typedef_and_struct_unpacked_arrays_preserves_element_width() {
    let sv = r#"typedef logic [7:0] byte_t;
typedef struct packed {
    logic [3:0] hi;
    logic [3:0] lo;
} pkt_t;

module sv_arr #(
    parameter int N = 2
) (
    input  byte_t arr [0:N-1],
    output pkt_t  pkts [0:N-1],
    input  int    words [0:N-1]
);
    always_comb begin
        for (int i = 0; i < N; i++) begin
            pkts[i] = pkt_t'(arr[i] ^ words[i][7:0]);
        end
    end
endmodule
"#;
    let lucid = r#"module top (
    input  bytes_def[2][8],
    input  words_def[2][32],
    output out_def[2][8],
    input  bytes_ov[4][8],
    input  words_ov[4][32],
    output out_ov[4][8]
) {
    sv_arr u_def
    sv_arr u_ov(#N(4))
    always {
        u_def.arr = bytes_def
        u_def.words = words_def
        out_def = u_def.pkts
        u_ov.arr = bytes_ov
        u_ov.words = words_ov
        out_ov = u_ov.pkts
    }
}
"#;
    let (mut workspace, _, _) = workspace_with_lucid_and_sv(lucid, sv);
    workspace.set_top(Some("top".to_owned()));

    let errors: Vec<_> = workspace
        .diagnostics()
        .into_iter()
        .filter(|d| d.severity == alchitry_diagnostics::Severity::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");

    let translation = workspace.translate();
    assert!(
        translation.diagnostics.is_empty(),
        "expected clean translation, got: {:#?}",
        translation.diagnostics
    );
    let top_sv = translation
        .files
        .iter()
        .find(|f| f.name == "top.sv")
        .expect("top.sv");
    assert!(
        top_sv
            .text
            .contains("logic [7:0] U_M_u_def_arr [0:_MP_u_def_N-1];")
            && top_sv
                .text
                .contains("logic [7:0] U_M_u_def_pkts [0:_MP_u_def_N-1];")
            && top_sv
                .text
                .contains("logic signed [31:0] U_M_u_def_words [0:_MP_u_def_N-1];")
            && top_sv
                .text
                .contains("assign U_M_u_def_arr[G_M_u_def_arr_0] = M_u_def_arr[G_M_u_def_arr_0];")
            && top_sv.text.contains(
                "assign M_u_def_pkts[G_M_u_def_pkts_0] = U_M_u_def_pkts[G_M_u_def_pkts_0];"
            ),
        "expected preserved typedef/struct/int element widths on default SV unpacked arrays:\n{}",
        top_sv.text
    );
    assert!(
        top_sv
            .text
            .contains("logic [7:0] U_M_u_ov_arr [0:_MP_u_ov_N-1];")
            && top_sv
                .text
                .contains("logic [7:0] U_M_u_ov_pkts [0:_MP_u_ov_N-1];")
            && top_sv
                .text
                .contains("logic signed [31:0] U_M_u_ov_words [0:_MP_u_ov_N-1];")
            && top_sv
                .text
                .contains("assign U_M_u_ov_arr[G_M_u_ov_arr_0] = M_u_ov_arr[G_M_u_ov_arr_0];")
            && top_sv
                .text
                .contains("assign M_u_ov_pkts[G_M_u_ov_pkts_0] = U_M_u_ov_pkts[G_M_u_ov_pkts_0];"),
        "expected preserved typedef/struct/int element widths on overridden SV unpacked arrays:\n{}",
        top_sv.text
    );
}

#[test]
fn generic_lucid_forwarding_unresolved_param_to_localparam_dependent_sv_port_reports_t0001() {
    let sv = r#"module sv_local_dep #(
    parameter int W = 8,
    localparam int HALF = W / 2
) (
    input  logic [HALF-1:0] arr [0:1],
    output logic [W-1:0]    out
);
    assign out = {arr[1], arr[0]};
endmodule
"#;
    // Required parameter `P` with no default or test value keeps `generic_caller`
    // generic when top == None so the overridden SV port cannot be concretely elaborated.
    let lucid = r#"module generic_caller #(
    P
) (
    input  a[2][8],
    output b[16]
) {
    sv_local_dep u(#W(P))
    always {
        u.arr = a
        b = u.out
    }
}
"#;
    let (mut workspace, _, _) = workspace_with_lucid_and_sv(lucid, sv);
    workspace.set_top(None);
    let _ = workspace.diagnostics();

    let translation = workspace.translate();
    assert!(
        translation
            .diagnostics
            .iter()
            .any(|d| d.code == "T0001" && d.message.contains("arr")),
        "expected T0001 for unresolved localparam-dependent SV port on generic caller, got: {:#?}",
        translation.diagnostics
    );
}
