use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use sv_adapter::{SvOccurrence, SvOptions, SvSource, SvSymbolKey, analyze, format};
use text_size::{TextRange, TextSize};

fn analyze_text(text: &str) -> Vec<SvOccurrence> {
    let source = SvSource {
        file: FileId(11),
        path: PathBuf::from("workspace/top.sv"),
        text: text.to_owned(),
    };
    analyze(&[source], &[], &SvOptions::default()).occurrences
}

fn occurrences_for<'a>(
    occurrences: &'a [SvOccurrence],
    key: &SvSymbolKey,
) -> Vec<&'a SvOccurrence> {
    occurrences
        .iter()
        .filter(|occurrence| &occurrence.key == key)
        .collect()
}

#[test]
fn indexes_module_ports_parameters_and_local_declarations_and_uses() {
    let text = "module child #(parameter int N = 1) (input logic a, output logic y);\n\
                logic tmp;\n\
                assign y = tmp + a;\n\
                endmodule\n\
                module top;\n\
                logic i, o;\n\
                child #(.N(2)) u (.a(i), .y(o));\n\
                endmodule\n";
    let occurrences = analyze_text(text);

    let module = occurrences_for(&occurrences, &SvSymbolKey::Module("child".into()));
    assert!(module.iter().any(|occurrence| occurrence.decl));
    assert!(module.iter().any(|occurrence| !occurrence.decl));

    let port = occurrences_for(&occurrences, &SvSymbolKey::Port("child".into(), "a".into()));
    assert!(port.iter().any(|occurrence| occurrence.decl));
    assert!(port.len() >= 3, "{port:#?}");

    let parameter = occurrences_for(
        &occurrences,
        &SvSymbolKey::Param("child".into(), "N".into()),
    );
    assert!(parameter.iter().any(|occurrence| occurrence.decl));
    assert!(parameter.iter().any(|occurrence| !occurrence.decl));

    let local_start = text.find("tmp").unwrap();
    let local = SvSymbolKey::Local(
        FileId(11),
        TextRange::new(
            TextSize::from(local_start as u32),
            TextSize::from((local_start + "tmp".len()) as u32),
        ),
    );
    let local_occurrences = occurrences_for(&occurrences, &local);
    assert!(local_occurrences.iter().any(|occurrence| occurrence.decl));
    assert!(local_occurrences.iter().any(|occurrence| !occurrence.decl));
}

#[test]
fn unresolved_instantiation_names_are_available_for_cross_language_links() {
    let text = "module top; logic input_data; lucid_child u (.data(input_data)); endmodule\n";
    let occurrences = analyze_text(text);

    assert!(
        occurrences_for(&occurrences, &SvSymbolKey::Module("lucid_child".into()))
            .iter()
            .any(|occurrence| !occurrence.decl)
    );
    assert!(
        occurrences_for(
            &occurrences,
            &SvSymbolKey::Port("lucid_child".into(), "data".into())
        )
        .iter()
        .any(|occurrence| !occurrence.decl)
    );
}

#[test]
fn formats_systemverilog_without_exposing_astli_types() {
    let formatted = format(
        std::path::Path::new("top.sv"),
        "module top; logic a; assign a=1; endmodule\n",
    )
    .unwrap();
    assert!(formatted.contains("assign a = 1;"), "{formatted}");
}

#[test]
fn preserves_escaped_identifier_tokens_while_formatting() {
    let formatted = format(
        std::path::Path::new("escaped.sv"),
        "module m;\nlogic \\a+b ;\nendmodule\n",
    )
    .unwrap();
    assert!(formatted.contains("logic \\a+b ;"), "{formatted}");
}
