use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use sv_adapter::{SvOccurrence, SvOptions, SvSource, SvSymbolKey, analyze};
use text_size::{TextRange, TextSize};

const HIERARCHY_FIXTURE: &str = "module child #(parameter int N = 1) (input logic a, output logic y);\n\
                logic tmp;\n\
                assign y = tmp + a;\n\
                endmodule\n\
                module top;\n\
                logic i, o;\n\
                child #(.N(2)) u (.a(i), .y(o));\n\
                endmodule\n";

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
fn indexes_module_and_parameter_occurrences() {
    let occurrences = analyze_text(HIERARCHY_FIXTURE);

    let module = occurrences_for(&occurrences, &SvSymbolKey::Module("child".into()));
    assert!(module.iter().any(|occurrence| occurrence.decl));
    assert!(module.iter().any(|occurrence| !occurrence.decl));

    let parameter = occurrences_for(
        &occurrences,
        &SvSymbolKey::Param("child".into(), "N".into()),
    );
    assert!(parameter.iter().any(|occurrence| occurrence.decl));
    assert!(parameter.iter().any(|occurrence| !occurrence.decl));
}

#[test]
fn indexes_port_occurrences() {
    let occurrences = analyze_text(HIERARCHY_FIXTURE);

    let port = occurrences_for(&occurrences, &SvSymbolKey::Port("child".into(), "a".into()));
    assert!(port.iter().any(|occurrence| occurrence.decl));
    assert!(port.len() >= 3, "{port:#?}");
}

#[test]
fn indexes_local_variable_occurrences() {
    let occurrences = analyze_text(HIERARCHY_FIXTURE);
    let local_start = HIERARCHY_FIXTURE.find("tmp").unwrap();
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
fn skip_diagnostics_files_excludes_occurrences_from_skipped_file() {
    let stub = SvSource {
        file: FileId(1),
        path: PathBuf::from("workspace/stub.sv"),
        text: "module stub(input logic a); endmodule\n".to_owned(),
    };
    let top = SvSource {
        file: FileId(2),
        path: PathBuf::from("workspace/top.sv"),
        text: "module top; logic sig_a; stub u (.a(sig_a)); endmodule\n".to_owned(),
    };
    let options = SvOptions {
        skip_diagnostics_files: [FileId(1)].into_iter().collect(),
        ..SvOptions::default()
    };

    let occurrences = analyze(&[stub, top], &[], &options).occurrences;
    assert!(
        occurrences
            .iter()
            .all(|occurrence| occurrence.file != FileId(1)),
        "{occurrences:#?}"
    );
    assert!(
        occurrences_for(&occurrences, &SvSymbolKey::Module("stub".into()))
            .iter()
            .any(|occurrence| occurrence.file == FileId(2) && !occurrence.decl)
    );
}

#[test]
fn unresolved_parameter_formal_and_implicit_named_port_connections_are_indexed() {
    let text = "module top;\n\
                logic data;\n\
                lucid_child #(.WIDTH(8)) u (.data);\n\
                endmodule\n";
    let occurrences = analyze_text(text);

    assert!(
        occurrences_for(
            &occurrences,
            &SvSymbolKey::Param("lucid_child".into(), "WIDTH".into())
        )
        .iter()
        .any(|occurrence| !occurrence.decl),
        "{occurrences:#?}"
    );
    assert!(
        occurrences_for(
            &occurrences,
            &SvSymbolKey::Port("lucid_child".into(), "data".into())
        )
        .iter()
        .any(|occurrence| !occurrence.decl),
        "{occurrences:#?}"
    );
}

#[test]
fn indexes_occurrences_across_multiple_files() {
    let child = SvSource {
        file: FileId(20),
        path: PathBuf::from("workspace/child.sv"),
        text: "module child #(parameter int P = 1) (input logic d); endmodule\n".to_owned(),
    };
    let top = SvSource {
        file: FileId(21),
        path: PathBuf::from("workspace/top.sv"),
        text: "module top; logic x; child #(.P(4)) u (.d(x)); endmodule\n".to_owned(),
    };

    let occurrences = analyze(&[child, top], &[], &SvOptions::default()).occurrences;
    let module_occ = occurrences_for(&occurrences, &SvSymbolKey::Module("child".into()));
    assert!(
        module_occ
            .iter()
            .any(|occurrence| occurrence.file == FileId(20) && occurrence.decl)
    );
    assert!(
        module_occ
            .iter()
            .any(|occurrence| occurrence.file == FileId(21) && !occurrence.decl)
    );

    let port_occ = occurrences_for(&occurrences, &SvSymbolKey::Port("child".into(), "d".into()));
    assert!(
        port_occ
            .iter()
            .any(|occurrence| occurrence.file == FileId(20) && occurrence.decl)
    );
    assert!(
        port_occ
            .iter()
            .any(|occurrence| occurrence.file == FileId(21) && !occurrence.decl)
    );
}

#[test]
fn macro_expanded_identifiers_are_filtered_out_of_occurrences() {
    let text = "`define SIG_NAME my_sig\n\
                module top;\n\
                logic `SIG_NAME;\n\
                logic out;\n\
                assign out = `SIG_NAME;\n\
                endmodule\n";
    let occurrences = analyze_text(text);

    for occurrence in &occurrences {
        let start = usize::from(occurrence.range.start());
        let end = usize::from(occurrence.range.end());
        assert_ne!(&text[start..end], "`SIG_NAME", "{occurrences:#?}");
    }
    assert!(
        occurrences_for(&occurrences, &SvSymbolKey::Module("top".into()))
            .iter()
            .any(|occurrence| occurrence.decl)
    );
}
