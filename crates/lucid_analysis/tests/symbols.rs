use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use lucid_analysis::{
    AnalysisDatabase, LucidSymbolKey, LucidSymbolOccurrence, Project, SourceFile,
    project_lucid_symbols,
};

fn slice<'a>(source: &'a str, occ: &LucidSymbolOccurrence) -> &'a str {
    let start = usize::from(occ.range.start());
    let end = usize::from(occ.range.end());
    &source[start..end]
}

#[test]
fn tracks_local_and_global_struct_members_and_struct_const_refs() {
    let db = AnalysisDatabase::default();
    let globals_src = "global Bus {\n    struct inner { val[8] }\n    struct packet { hdr<inner>, ready }\n    const DEFAULT = <packet>(.hdr(<inner>(.val(8d1))), .ready(1b1))\n}\n";
    let top_src = "module top (input p<Bus.packet>, output o[8]) {\n    struct local_s { a[8], b[8] }\n    sig ls<local_s>\n    const LC = <local_s>(.a(8d1), .b(8d2))\n    always {\n        ls.a = p.hdr.val + Bus.DEFAULT.hdr.val + LC.b\n        o = ls.a\n    }\n}\n";
    let f0 = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("globals.luc"),
        globals_src.to_owned(),
    );
    let f1 = SourceFile::new(&db, FileId(1), PathBuf::from("top.luc"), top_src.to_owned());
    let project = Project::new(&db, vec![f0, f1], Vec::new(), Vec::new(), None);
    let symbols = project_lucid_symbols(&db, project);

    // LocalStructMember decl + refs (struct_const .a, .b, ls.a, LC.b)
    let local_member_decls: Vec<_> = symbols
        .iter()
        .filter(|o| matches!(o.key, LucidSymbolKey::LocalStructMember(_, _)) && o.decl)
        .collect();
    assert_eq!(local_member_decls.len(), 2, "{symbols:#?}");
    let local_member_refs: Vec<_> = symbols
        .iter()
        .filter(|o| matches!(o.key, LucidSymbolKey::LocalStructMember(_, _)) && !o.decl)
        .map(|o| slice(top_src, o))
        .collect();
    assert!(local_member_refs.contains(&"a"), "{local_member_refs:?}");
    assert!(local_member_refs.contains(&"b"), "{local_member_refs:?}");

    // GlobalStructMember refs from StructConst, port, and global const struct
    let global_val_refs = symbols
        .iter()
        .filter(|o| {
            o.key == LucidSymbolKey::GlobalStructMember("Bus".into(), "inner".into(), "val".into())
                && !o.decl
        })
        .count();
    assert_eq!(global_val_refs, 3, "{symbols:#?}");

    let global_hdr_refs = symbols
        .iter()
        .filter(|o| {
            o.key == LucidSymbolKey::GlobalStructMember("Bus".into(), "packet".into(), "hdr".into())
                && !o.decl
        })
        .count();
    assert_eq!(global_hdr_refs, 3, "{symbols:#?}");
}

#[test]
fn tracks_module_refs_extern_files_and_local_enums() {
    let db = AnalysisDatabase::default();
    let ext_src = "module ext_helper (input sig_in) {}\n";
    let top_src = "module top (input a, output o[2]) {\n    enum State { IDLE, RUN }\n    ext_helper h (.sig_in(a))\n    always {\n        o = State.RUN\n    }\n}\n";
    let ext_file = SourceFile::new(&db, FileId(0), PathBuf::from("ext.luc"), ext_src.to_owned());
    let top_file = SourceFile::new(&db, FileId(1), PathBuf::from("top.luc"), top_src.to_owned());
    let project = Project::new(&db, vec![top_file], vec![ext_file], Vec::new(), None);
    let symbols = project_lucid_symbols(&db, project);

    assert!(symbols.iter().any(|o| {
        o.key == LucidSymbolKey::Module("ext_helper".into()) && o.decl && o.file == FileId(0)
    }));
    assert!(symbols.iter().any(|o| {
        o.key == LucidSymbolKey::Module("ext_helper".into()) && !o.decl && o.file == FileId(1)
    }));
    assert!(symbols.iter().any(|o| {
        o.key == LucidSymbolKey::Port("ext_helper".into(), "sig_in".into())
            && !o.decl
            && o.file == FileId(1)
    }));

    let run_decl = symbols
        .iter()
        .find(|o| o.file == FileId(1) && o.decl && slice(top_src, o) == "RUN")
        .expect("RUN variant declaration");
    assert!(
        symbols
            .iter()
            .any(|o| { o.key == run_decl.key && !o.decl && slice(top_src, o) == "RUN" })
    );
}

#[test]
fn assign_block_resolves_connections_for_homogeneous_but_not_mixed_instances() {
    let db = AnalysisDatabase::default();
    let src = "module m_a (input clk) {}\nmodule m_b (input clk) {}\nmodule top (input clk) {\n    .clk(clk) {\n        m_a a1\n        m_a a2\n    }\n    .clk(clk) {\n        m_a a3\n        m_b b1\n    }\n}\n";
    let file = SourceFile::new(&db, FileId(0), PathBuf::from("assign.luc"), src.to_owned());
    let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);
    let symbols = project_lucid_symbols(&db, project);

    let m_a_clk_refs = symbols
        .iter()
        .filter(|o| o.key == LucidSymbolKey::Port("m_a".into(), "clk".into()) && !o.decl)
        .count();
    let m_b_clk_refs = symbols
        .iter()
        .filter(|o| o.key == LucidSymbolKey::Port("m_b".into(), "clk".into()) && !o.decl)
        .count();
    assert_eq!(m_a_clk_refs, 1, "{symbols:#?}");
    assert_eq!(m_b_clk_refs, 0, "{symbols:#?}");
}

#[test]
fn repeat_loop_variable_scoping_and_global_to_global_references() {
    let db = AnalysisDatabase::default();
    let src = "global Base {\n    enum Mode { ON, OFF }\n    struct cfg { val[4] }\n    const C = <cfg>(.val(4d1))\n}\nglobal Derived {\n    const M = Base.Mode.ON\n    const V = Base.C.val\n    struct wrap { inner<Base.cfg> }\n}\nmodule top (output o[4]) {\n    sig i[4]\n    always {\n        i = 4d1\n        repeat(i, 2) {\n            o = i\n        }\n        o = i\n    }\n}\n";
    let file = SourceFile::new(&db, FileId(0), PathBuf::from("scope.luc"), src.to_owned());
    let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);
    let symbols = project_lucid_symbols(&db, project);

    // Global-to-global references
    assert!(symbols.iter().any(|o| {
        o.key == LucidSymbolKey::GlobalEnumVariant("Base".into(), "Mode".into(), "ON".into())
            && !o.decl
    }));
    assert!(symbols.iter().any(|o| {
        o.key == LucidSymbolKey::GlobalStructMember("Base".into(), "cfg".into(), "val".into())
            && !o.decl
    }));
    assert!(
        symbols
            .iter()
            .any(|o| { o.key == LucidSymbolKey::Global("Base".into(), "cfg".into()) && !o.decl })
    );

    // Repeat loop variable `i` shadows module `sig i` only inside the repeat block
    let i_decls: Vec<_> = symbols
        .iter()
        .filter(|o| o.decl && slice(src, o) == "i")
        .collect();
    assert_eq!(i_decls.len(), 2, "{symbols:#?}");
    let sig_i_key = &i_decls[0].key;
    let repeat_i_key = &i_decls[1].key;
    assert_ne!(sig_i_key, repeat_i_key);
    assert_eq!(
        symbols
            .iter()
            .filter(|o| !o.decl && o.key == *repeat_i_key)
            .count(),
        1
    );
    assert_eq!(
        symbols
            .iter()
            .filter(|o| !o.decl && o.key == *sig_i_key)
            .count(),
        2
    );
}
