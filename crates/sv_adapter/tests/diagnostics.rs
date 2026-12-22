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
