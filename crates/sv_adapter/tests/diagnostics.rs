use std::path::PathBuf;

use alchitry_diagnostics::{FileId, Origin, Severity};
use sv_adapter::{SvOptions, SvSource, analyze};

fn run(text: &str, options: SvOptions) -> Vec<alchitry_diagnostics::Diagnostic> {
    let source = SvSource {
        file: FileId(7),
        path: PathBuf::from("top.sv"),
        text: text.to_owned(),
    };
    analyze(&[source], &[], &options).diagnostics
}

fn options() -> SvOptions {
    SvOptions {
        lint: false,
        ..SvOptions::default()
    }
}

#[test]
fn malformed_systemverilog_reports_a_syntax_diagnostic_with_its_source_range() {
    let text = "module top(";
    let diagnostics = run(text, options());

    let diagnostic = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "unclosed-at-end-of-file")
        .expect("unclosed module syntax diagnostic");
    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.origin, Origin::SystemVerilog);
    assert_eq!(diagnostic.file, FileId(7));
    assert_eq!(usize::from(diagnostic.range.start()), 10);
    assert_eq!(usize::from(diagnostic.range.end()), text.len());
}

#[test]
fn reports_unknown_port_connection_diagnostic() {
    let diagnostics = run(
        "module child(input logic known); endmodule\nmodule top; logic a; child u(.missing(a)); endmodule\n",
        options(),
    );

    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code.contains("port")),
        "{diagnostics:#?}"
    );
}

#[test]
fn reports_unknown_module_definition_diagnostic() {
    let diagnostics = run("module top; absent v(); endmodule\n", options());

    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "unknown-definition"),
        "{diagnostics:#?}"
    );
}

#[test]
fn missing_include_is_reported() {
    let diagnostics = run(
        "`include \"missing.svh\"\nmodule top; endmodule\n",
        options(),
    );

    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "include-not-found"),
        "{diagnostics:#?}"
    );
}

#[test]
fn macro_expansion_diagnostic_maps_to_the_macro_call_site() {
    let text = "`define BAD_MODULE absent\nmodule top; `BAD_MODULE u(); endmodule\n";
    let diagnostics = run(text, options());
    let macro_call = text.find("`BAD_MODULE u").unwrap();
    let diagnostic = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "unknown-definition")
        .expect("unknown module diagnostic");

    assert_eq!(diagnostic.file, FileId(7));
    assert_eq!(usize::from(diagnostic.range.start()), macro_call);
}

#[test]
fn known_modules_suppress_only_unknown_definition_findings() {
    let mut configured = options();
    configured.known_modules.push("lucid_child".to_owned());
    let diagnostics = run(
        "module top; lucid_child u(); \\lucid_child e(); absent v(); endmodule\n",
        configured,
    );

    assert!(!diagnostics.is_empty(), "expected diagnostic for `absent`");
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.message.contains("absent")),
        "{diagnostics:#?}"
    );
}

#[test]
fn lint_disabled_suppresses_lint_diagnostics() {
    let source = "module top(input logic clk, input logic data);\nlogic q;\nalways_ff @(posedge clk) q = data;\nendmodule\n";
    let without_lint = run(source, options());

    assert!(
        without_lint
            .iter()
            .all(|diagnostic| diagnostic.code != "always-ff-non-blocking"),
        "{without_lint:#?}"
    );
}

#[test]
fn lowrisc_lint_rules_are_disabled_by_default() {
    let source = "module top(input logic clk, input logic data);\nlogic q;\nalways_ff @(posedge clk) q <= data;\nendmodule\n";
    let with_lint = run(
        source,
        SvOptions {
            lint: true,
            ..SvOptions::default()
        },
    );

    assert!(
        with_lint
            .iter()
            .all(|diagnostic| diagnostic.code != "port-name-suffix"),
        "{with_lint:#?}"
    );
}

#[test]
fn correctness_lint_rules_remain_enabled_when_lint_is_enabled() {
    let source = "module top(input logic clk, input logic data);\nlogic q;\nalways_ff @(posedge clk) q = data;\nendmodule\n";
    let with_lint = run(
        source,
        SvOptions {
            lint: true,
            ..SvOptions::default()
        },
    );

    assert!(
        with_lint
            .iter()
            .any(|diagnostic| diagnostic.code == "always-ff-non-blocking"),
        "{with_lint:#?}"
    );
}

#[test]
fn variable_initializer_warning_is_suppressed_in_testbench_files() {
    let source = "module top_tb;\n    logic clk = 0;\n    logic q;\n    always_ff @(posedge clk) q = 1'b1;\nendmodule\n";
    let normal = run(
        source,
        SvOptions {
            lint: true,
            ..SvOptions::default()
        },
    );
    assert!(
        normal
            .iter()
            .any(|diagnostic| diagnostic.code == "variable-initializer"),
        "{normal:#?}"
    );

    let testbench = run(
        source,
        SvOptions {
            lint: true,
            testbench_files: [FileId(7)].into_iter().collect(),
            ..SvOptions::default()
        },
    );
    assert!(
        testbench
            .iter()
            .all(|diagnostic| diagnostic.code != "variable-initializer"),
        "{testbench:#?}"
    );
    assert!(
        testbench
            .iter()
            .any(|diagnostic| diagnostic.code == "always-ff-non-blocking"),
        "{testbench:#?}"
    );
}

#[test]
fn skip_diagnostics_files_suppresses_diagnostics_while_preserving_cross_file_definitions() {
    let stub = SvSource {
        file: FileId(1),
        path: PathBuf::from("stub.sv"),
        text: "module prim(input logic clk, input logic d);\nlogic q;\nalways_ff @(posedge clk) q = d;\nabsent_dep x();\nendmodule\n"
            .to_owned(),
    };
    let top = SvSource {
        file: FileId(2),
        path: PathBuf::from("top.sv"),
        text: "module top(input logic clk, input logic d);\nprim u(.clk(clk), .d(d));\nendmodule\n"
            .to_owned(),
    };
    let options = SvOptions {
        lint: true,
        skip_diagnostics_files: [FileId(1)].into_iter().collect(),
        ..SvOptions::default()
    };

    let analysis = analyze(&[stub, top], &[], &options);
    assert!(
        analysis
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.file != FileId(1)),
        "{:#?}",
        analysis.diagnostics
    );
    assert!(
        analysis
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "unknown-definition"),
        "{:#?}",
        analysis.diagnostics
    );
    assert!(analysis.modules.iter().any(|module| module.name == "prim"));
}

#[test]
fn valid_and_invalid_lint_waivers_are_handled() {
    let valid_waived = "module top(input logic clk, input logic data);\n\
                        logic q;\n\
                        (* astli_allow = \"always-ff-non-blocking\" *)\n\
                        always_ff @(posedge clk) q = data;\n\
                        endmodule\n";
    let waived_diagnostics = run(
        valid_waived,
        SvOptions {
            lint: true,
            ..SvOptions::default()
        },
    );
    assert!(
        waived_diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "always-ff-non-blocking"),
        "{waived_diagnostics:#?}"
    );
    assert!(
        waived_diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "invalid-waiver"),
        "{waived_diagnostics:#?}"
    );

    let invalid_waiver = "module top(input logic clk, input logic data);\n\
                          logic q;\n\
                          (* astli_allow = \"no-such-rule\" *)\n\
                          always_ff @(posedge clk) q <= data;\n\
                          endmodule\n";
    let invalid_diagnostics = run(
        invalid_waiver,
        SvOptions {
            lint: true,
            ..SvOptions::default()
        },
    );
    assert!(
        invalid_diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "invalid-waiver"),
        "{invalid_diagnostics:#?}"
    );
}

#[test]
fn syntax_errors_with_lint_enabled_are_deduplicated() {
    let text = "module top(";
    let diagnostics = run(
        text,
        SvOptions {
            lint: true,
            ..SvOptions::default()
        },
    );
    let unclosed: Vec<_> = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "unclosed-at-end-of-file")
        .collect();
    assert_eq!(unclosed.len(), 1, "{diagnostics:#?}");
}

#[test]
fn multi_file_diagnostics_are_sorted_by_path() {
    let second = SvSource {
        file: FileId(10),
        path: PathBuf::from("z_file.sv"),
        text: "module z; missing_z u(); endmodule\n".to_owned(),
    };
    let first = SvSource {
        file: FileId(20),
        path: PathBuf::from("a_file.sv"),
        text: "module a; missing_a u(); endmodule\n".to_owned(),
    };

    let diagnostics = analyze(&[second, first], &[], &options()).diagnostics;
    let files: Vec<_> = diagnostics
        .iter()
        .map(|diagnostic| diagnostic.file)
        .collect();
    assert_eq!(files, vec![FileId(20), FileId(10)], "{diagnostics:#?}");
}

#[test]
fn included_header_diagnostics_are_attributed_to_header_file() {
    let source = SvSource {
        file: FileId(1),
        path: PathBuf::from("src/top.sv"),
        text: "`include \"bad.svh\"\nmodule top; endmodule\n".to_owned(),
    };
    let header = SvSource {
        file: FileId(2),
        path: PathBuf::from("src/bad.svh"),
        text: "`include \"does_not_exist.svh\"\n".to_owned(),
    };

    let diagnostics = analyze(&[source], &[header], &options()).diagnostics;
    let missing = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "include-not-found")
        .expect("expected include-not-found diagnostic");
    assert_eq!(missing.file, FileId(2), "{diagnostics:#?}");
}

#[test]
fn empty_sources_and_headers_return_default_analysis() {
    let analysis = analyze(&[], &[], &SvOptions::default());
    assert_eq!(analysis, sv_adapter::SvAnalysis::default());
}

#[test]
fn reports_built_and_design_lint_rules() {
    let text = r#"
package unused_pkg;
    localparam int P = 1;
endpackage

module child #(parameter int W = 8) (
    input logic [W-1:0] a,
    input logic         en,
    output logic [3:0]  y
);
    assign y = a;
endmodule

module top (
    input logic        sel,
    input logic [7:0]  din,
    input logic [1:0]  mode,
    output logic       latch_out,
    output logic [3:0] narrow_out,
    output logic       undriven_out
);
    import unused_pkg::*;
    logic unused_sig;
    logic [7:0] wide_val;
    assign wide_val = din;

    always_comb begin
        if (sel)
            latch_out = din[0];
    end

    logic [3:0] case_out;
    always_comb begin
        case (mode)
            2'd0: case_out = 4'd1;
            2'd1: case_out = 4'd2;
            default: ;
        endcase
    end

    logic [3:0] incomplete_out;
    always_comb begin
        incomplete_out = 4'd0;
        case (mode)
            2'd0: incomplete_out = 4'd1;
            2'd1: incomplete_out = 4'd2;
        endcase
    end

    assign narrow_out = case_out ^ incomplete_out;

    child u_child (
        .a(wide_val),
        .y()
    );
endmodule
"#;
    let diagnostics = run(
        text,
        SvOptions {
            lint: true,
            top_modules: vec!["top".to_owned()],
            ..SvOptions::default()
        },
    );
    let codes: Vec<&str> = diagnostics.iter().map(|d| d.code).collect();
    for expected in [
        "inferred-latch",
        "width-trunc",
        "undriven-signal",
        "unused-signal",
        "unused-import",
        "unconnected-input",
        "case-incomplete",
    ] {
        assert!(
            codes.contains(&expected),
            "expected diagnostic `{expected}`, got: {diagnostics:#?}"
        );
    }
}

#[test]
fn reports_unset_parameter_and_generate_elaboration_errors_from_built() {
    let text = r#"
module needs_param #(parameter int W) (
    input logic [W-1:0] a,
    output logic [W-1:0] y
);
    if (W == 0) begin : g_bad
        $error("W must be positive");
    end
    assign y = a;
endmodule

module top (
    input logic [7:0] a,
    output logic [7:0] y
);
    needs_param u_missing (.a(a), .y(y));
    needs_param #(.W(0)) u_zero (.a(a), .y());
endmodule
"#;
    let diagnostics = run(
        text,
        SvOptions {
            lint: false,
            top_modules: vec!["top".to_owned()],
            ..SvOptions::default()
        },
    );
    assert!(
        diagnostics.iter().any(|d| d.code == "unset-parameter"),
        "expected unset-parameter diagnostic: {diagnostics:#?}"
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error && d.message.contains("W must be positive")),
        "expected generate-block $error diagnostic: {diagnostics:#?}"
    );
}

#[test]
fn reusable_defaultless_module_does_not_false_error_unless_selected_as_top() {
    let text = "module reusable #(parameter int W) (input logic [W-1:0] a, output logic [W-1:0] y); assign y = a; endmodule\n";
    let standalone = run(text, options());
    assert!(
        standalone.iter().all(|d| d.code != "unset-parameter"),
        "reusable module should not emit unset-parameter when not top: {standalone:#?}"
    );

    let as_top = run(
        text,
        SvOptions {
            lint: false,
            top_modules: vec!["reusable".to_owned()],
            ..SvOptions::default()
        },
    );
    assert!(
        as_top.iter().any(|d| d.code == "unset-parameter"),
        "explicit top with defaultless param should emit unset-parameter: {as_top:#?}"
    );
}

#[test]
fn astli_allow_waivers_cover_design_and_built_lint_rules() {
    let text = r#"
module top (
    input logic       sel,
    input logic [7:0] din,
    output logic      latch_out,
    output logic [3:0] narrow_out
);
    (* astli_allow = "unused-signal" *)
    logic unused_ok;

    (* astli_allow = "inferred-latch" *)
    always_comb begin
        if (sel)
            latch_out = din[0];
    end

    (* astli_allow = "width-trunc" *)
    assign narrow_out = din;
endmodule
"#;
    let diagnostics = run(
        text,
        SvOptions {
            lint: true,
            top_modules: vec!["top".to_owned()],
            ..SvOptions::default()
        },
    );
    for waived in [
        "unused-signal",
        "inferred-latch",
        "width-trunc",
        "invalid-waiver",
    ] {
        assert!(
            diagnostics.iter().all(|d| d.code != waived),
            "expected `{waived}` to be waived: {diagnostics:#?}"
        );
    }
}

#[test]
fn preserves_astli_lint_auto_fixes_with_exact_source_edits() {
    let text = "module top(input logic clk, output logic y);\n    always_ff @(posedge clk) begin\n        int count = 0;\n        y <= count[0];\n    end\nendmodule\n";
    let source = SvSource {
        file: FileId(9),
        path: PathBuf::from("top.sv"),
        text: text.to_owned(),
    };
    let analysis = analyze(&[source], &[], &SvOptions::default());
    let fix = analysis
        .diagnostic_fixes
        .iter()
        .find(|fix| fix.code == "explicit-static")
        .expect("expected explicit-static auto-fix");
    assert_eq!(fix.file, FileId(9));
    assert_eq!(fix.edits.len(), 1);
    assert_eq!(fix.edits[0].file, FileId(9));
    assert_eq!(fix.edits[0].replacement, "static ");
}

#[test]
fn lint_cache_reuses_unchanged_files_and_invalidates_edited_files() {
    let mut cache = sv_adapter::SvLintCache::default();
    let a = SvSource {
        file: FileId(1),
        path: PathBuf::from("a.sv"),
        text: "module a(input logic x, output logic y); assign y = x; endmodule\n".to_owned(),
    };
    let b = SvSource {
        file: FileId(2),
        path: PathBuf::from("b.sv"),
        text: "module b(input logic x, output logic y); assign y = x; endmodule\n".to_owned(),
    };

    let _ = sv_adapter::analyze_with_cache(
        &[a.clone(), b.clone()],
        &[],
        &SvOptions::default(),
        Some(&mut cache),
    );
    assert_eq!(cache.stats(), (0, 2));
    assert_eq!(cache.len(), 2);

    // Edit only `b.sv`; `a.sv` must hit the lint cache while `b.sv` misses.
    let b_edited = SvSource {
        file: FileId(2),
        path: PathBuf::from("b.sv"),
        text: "module b(input logic clk, input logic d, output logic q); always_ff @(posedge clk) q = d; endmodule\n"
            .to_owned(),
    };
    let analysis = sv_adapter::analyze_with_cache(
        &[a, b_edited],
        &[],
        &SvOptions::default(),
        Some(&mut cache),
    );
    assert_eq!(cache.stats(), (1, 3));
    assert!(
        analysis
            .diagnostics
            .iter()
            .any(|d| d.file == FileId(2) && d.code == "always-ff-non-blocking"),
        "{:#?}",
        analysis.diagnostics
    );
}

#[test]
fn options_defines_and_include_dirs_control_preprocessing() {
    let source = SvSource {
        file: FileId(1),
        path: PathBuf::from("src/top.sv"),
        text: "`include \"cfg.svh\"\nmodule top(output logic [`EXTRA_W-1:0] y); assign y = '0; endmodule\n"
            .to_owned(),
    };
    let header = SvSource {
        file: FileId(2),
        path: PathBuf::from("inc/cfg.svh"),
        text: "`ifdef ENABLE_WIDE\n`define EXTRA_W 16\n`else\n`define EXTRA_W 4\n`endif\n"
            .to_owned(),
    };
    let options = SvOptions {
        lint: true,
        defines: vec![("ENABLE_WIDE".to_owned(), "1".to_owned())],
        include_dirs: vec![PathBuf::from("inc")],
        ..SvOptions::default()
    };
    let analysis = analyze(&[source], &[header], &options);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:#?}",
        analysis.diagnostics
    );
    let top = analysis.modules.iter().find(|m| m.name == "top").unwrap();
    assert_eq!(
        top.ports[0].ty,
        sv_adapter::SvType::Bits {
            width: 16,
            range: Some(sv_adapter::SvRange { left: 15, right: 0 }),
        }
    );
}
