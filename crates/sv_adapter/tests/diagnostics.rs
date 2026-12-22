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
fn semantic_unknown_port_and_module_diagnostics_are_reported() {
    let diagnostics = run(
        "module child(input logic known); endmodule\nmodule top; logic a; child u(.missing(a)); absent v(); endmodule\n",
        options(),
    );

    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code.contains("port")),
        "{diagnostics:#?}"
    );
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
        "module top; lucid_child u(); absent v(); endmodule\n",
        configured,
    );

    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.message.contains("absent")),
        "{diagnostics:#?}"
    );
}

#[test]
fn lint_can_be_disabled_and_lowrisc_is_disabled_without_disabling_correctness() {
    let source = "module top(input logic clk, input logic data);\nlogic q;\nalways_ff @(posedge clk) q = data;\nendmodule\n";
    let without_lint = run(source, options());
    let with_lint = run(
        source,
        SvOptions {
            lint: true,
            ..SvOptions::default()
        },
    );

    assert!(
        without_lint
            .iter()
            .all(|diagnostic| diagnostic.code != "port-name-suffix")
    );
    assert!(
        with_lint
            .iter()
            .all(|diagnostic| diagnostic.code != "port-name-suffix"),
        "{with_lint:#?}"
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
