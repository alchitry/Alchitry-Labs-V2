use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use sv_adapter::{SvLocalKind, SvOccurrence, SvOptions, SvSource, SvSymbolKey, analyze};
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
        SvLocalKind::Variable,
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

#[test]
fn indexes_packages_imports_interfaces_modports_classes_and_struct_fields() {
    let pkg = SvSource {
        file: FileId(1),
        path: PathBuf::from("rtl/my_pkg.sv"),
        text: "package my_pkg;\n\
               localparam int BUS_W = 8;\n\
               typedef struct packed {\n\
                   logic [BUS_W-1:0] addr;\n\
                   logic             valid;\n\
               } req_t;\n\
               typedef enum logic [1:0] { IDLE, RUN } state_e;\n\
               class helper_c;\n\
               endclass\n\
               endpackage\n"
            .to_owned(),
    };
    let iface = SvSource {
        file: FileId(2),
        path: PathBuf::from("rtl/my_bus.sv"),
        text: "interface my_bus;\n\
                   logic req;\n\
                   modport master (output req);\n\
               endinterface\n"
            .to_owned(),
    };
    let top = SvSource {
        file: FileId(3),
        path: PathBuf::from("rtl/top.sv"),
        text: "module worker(my_bus.master bus, input logic a);\n\
                   import my_pkg::req_t;\n\
                   import my_pkg::IDLE;\n\
                   function automatic logic id(input logic a);\n\
                       return a;\n\
                   endfunction\n\
                   req_t r;\n\
                   my_pkg::state_e st;\n\
                   my_pkg::helper_c h;\n\
                   assign r.addr = my_pkg::BUS_W;\n\
                   assign r.valid = id(a);\n\
                   assign bus.req = r.valid;\n\
                   assign st = IDLE;\n\
               endmodule\n\
               module top(input logic a);\n\
                   my_bus u_bus();\n\
                   worker u_w(.bus(u_bus.master), .a(a));\n\
               endmodule\n\
               module checker_m; endmodule\n\
               bind worker checker_m u_chk();\n"
            .to_owned(),
    };

    let occurrences = analyze(
        &[pkg.clone(), iface.clone(), top.clone()],
        &[],
        &SvOptions::default(),
    )
    .occurrences;

    // Package declaration + import + scoped reference.
    let pkg_occ = occurrences_for(&occurrences, &SvSymbolKey::Package("my_pkg".into()));
    assert!(
        pkg_occ.iter().any(|o| o.file == FileId(1) && o.decl),
        "{pkg_occ:#?}"
    );
    assert!(
        pkg_occ.iter().any(|o| o.file == FileId(3) && !o.decl),
        "{pkg_occ:#?}"
    );

    // Interface declaration + port type + instance.
    let iface_occ = occurrences_for(&occurrences, &SvSymbolKey::Interface("my_bus".into()));
    assert!(
        iface_occ.iter().any(|o| o.file == FileId(2) && o.decl),
        "{iface_occ:#?}"
    );
    assert!(
        iface_occ
            .iter()
            .filter(|o| o.file == FileId(3) && !o.decl)
            .count()
            >= 2,
        "{iface_occ:#?}"
    );

    // Imported struct typedef (`req_t`) has SvLocalKind::Struct and links across files.
    let req_start = pkg.text.find("req_t").unwrap();
    let req_key = SvSymbolKey::Local(
        FileId(1),
        TextRange::new(
            TextSize::from(req_start as u32),
            TextSize::from((req_start + "req_t".len()) as u32),
        ),
        SvLocalKind::Struct,
    );
    let req_occ = occurrences_for(&occurrences, &req_key);
    assert!(
        req_occ.iter().any(|o| o.file == FileId(1) && o.decl),
        "{req_occ:#?}"
    );
    assert!(
        req_occ
            .iter()
            .filter(|o| o.file == FileId(3) && !o.decl)
            .count()
            >= 2,
        "expected import and type use of req_t: {req_occ:#?}"
    );

    // Struct field `addr` links declaration (`SiteKind::Field`) and member access (`SiteKind::Member`).
    let addr_start = pkg.text.find("addr").unwrap();
    let addr_key = SvSymbolKey::Field(
        FileId(1),
        TextRange::new(
            TextSize::from(addr_start as u32),
            TextSize::from((addr_start + "addr".len()) as u32),
        ),
    );
    let addr_occ = occurrences_for(&occurrences, &addr_key);
    assert!(
        addr_occ.iter().any(|o| o.file == FileId(1) && o.decl),
        "{addr_occ:#?}"
    );
    assert!(
        addr_occ.iter().any(|o| o.file == FileId(3) && !o.decl),
        "{addr_occ:#?}"
    );

    // Class declaration + scoped use.
    let class_start = pkg.text.find("helper_c").unwrap();
    let class_key = SvSymbolKey::Class(
        FileId(1),
        TextRange::new(
            TextSize::from(class_start as u32),
            TextSize::from((class_start + "helper_c".len()) as u32),
        ),
    );
    let class_occ = occurrences_for(&occurrences, &class_key);
    assert!(
        class_occ.iter().any(|o| o.file == FileId(1) && o.decl),
        "{class_occ:#?}"
    );
    assert!(
        class_occ.iter().any(|o| o.file == FileId(3) && !o.decl),
        "{class_occ:#?}"
    );

    // Modport `master` has SvLocalKind::Modport and links decl + use.
    let mp_start = iface.text.find("master").unwrap();
    let mp_key = SvSymbolKey::Local(
        FileId(2),
        TextRange::new(
            TextSize::from(mp_start as u32),
            TextSize::from((mp_start + "master".len()) as u32),
        ),
        SvLocalKind::Modport,
    );
    let mp_occ = occurrences_for(&occurrences, &mp_key);
    assert!(
        mp_occ.iter().any(|o| o.file == FileId(2) && o.decl),
        "{mp_occ:#?}"
    );
    assert!(
        mp_occ.iter().any(|o| o.file == FileId(3) && !o.decl),
        "{mp_occ:#?}"
    );

    // Function parameter `a` in `function id(input logic a)` does NOT collide with module port `a`.
    let fn_arg_start = top.text.find("id(input logic a)").unwrap() + "id(input logic ".len();
    let fn_arg_occ = occurrences
        .iter()
        .find(|o| o.file == FileId(3) && o.range.start() == TextSize::from(fn_arg_start as u32))
        .expect("function argument occurrence");
    assert!(
        matches!(
            fn_arg_occ.key,
            SvSymbolKey::Local(FileId(3), _, SvLocalKind::Variable)
        ),
        "expected function arg to be Local Variable, got: {fn_arg_occ:#?}"
    );

    // `bind worker` indexes `worker` as a non-decl Module reference.
    let bind_worker_start = top.text.find("bind worker").unwrap() + "bind ".len();
    assert!(
        occurrences.iter().any(|o| {
            o.file == FileId(3)
                && !o.decl
                && o.key == SvSymbolKey::Module("worker".into())
                && o.range.start() == TextSize::from(bind_worker_start as u32)
        }),
        "expected bind target occurrence for worker"
    );
}

#[test]
fn indexes_include_directives_and_macro_definitions_and_calls() {
    let header = SvSource {
        file: FileId(1),
        path: PathBuf::from("rtl/defs.svh"),
        text: "`define DATA_W 8\n".to_owned(),
    };
    let top = SvSource {
        file: FileId(2),
        path: PathBuf::from("rtl/top.sv"),
        text: "`include \"defs.svh\"\nmodule top(output logic [`DATA_W-1:0] y); assign y = '0; endmodule\n"
            .to_owned(),
    };
    let occurrences = analyze(
        std::slice::from_ref(&top),
        std::slice::from_ref(&header),
        &SvOptions::default(),
    )
    .occurrences;

    // `include "defs.svh"` indexes the quoted path pointing to FileId(1).
    let inc = occurrences
        .iter()
        .find(|o| o.file == FileId(2) && o.key == SvSymbolKey::Include(FileId(1)))
        .expect("expected Include occurrence");
    assert!(!inc.decl);
    assert_eq!(
        &top.text[usize::from(inc.range.start())..usize::from(inc.range.end())],
        "\"defs.svh\""
    );

    // Macro `DATA_W` links `define DATA_W` in header with `` `DATA_W `` (excluding backtick) in top.
    let def_start = header.text.find("DATA_W").unwrap();
    let macro_key = SvSymbolKey::Macro(
        FileId(1),
        TextRange::new(
            TextSize::from(def_start as u32),
            TextSize::from((def_start + "DATA_W".len()) as u32),
        ),
    );
    let macro_occ = occurrences_for(&occurrences, &macro_key);
    assert!(
        macro_occ.iter().any(|o| o.file == FileId(1) && o.decl),
        "{macro_occ:#?}"
    );
    let call_occ = macro_occ
        .iter()
        .find(|o| o.file == FileId(2) && !o.decl)
        .expect("expected macro call occurrence");
    assert_eq!(
        &top.text[usize::from(call_occ.range.start())..usize::from(call_occ.range.end())],
        "DATA_W"
    );
}
