use std::path::PathBuf;

use alchitry_diagnostics::{FileId, Severity};
use lucid_analysis::{
    AnalysisDatabase, ModuleRef, Project, Scope, SourceFile, check_module, default_env,
    project_diagnostics, project_index,
};
use lucid_syntax::{ast, parse};

fn diagnostics(source: &str) -> Vec<alchitry_diagnostics::Diagnostic> {
    let parsed = parse(source);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    let db = AnalysisDatabase::default();
    let file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("check.luc"),
        source.to_owned(),
    );
    project_diagnostics(
        &db,
        Project::new(&db, vec![file], Vec::new(), Vec::new(), None),
    )
}

#[test]
fn sig_initializer_truncation_warns_l0205() {
    let output = diagnostics("module checks () {\n    sig narrow[4] = 8d31\n}\n");
    assert!(
        output.iter().any(|diagnostic| diagnostic.code == "L0205"),
        "{output:#?}"
    );
    assert!(
        output
            .iter()
            .all(|diagnostic| diagnostic.origin == alchitry_diagnostics::Origin::LucidSemantic)
    );
}

#[test]
fn duplicate_body_sig_reports_l0302() {
    let output = diagnostics("module checks () {\n    sig duplicate[1]\n    sig duplicate[1]\n}\n");
    assert!(
        output.iter().any(|diagnostic| diagnostic.code == "L0302"),
        "{output:#?}"
    );
}

#[test]
fn nonconstant_const_reports_l0202() {
    let output = diagnostics("module checks (input ready) {\n    const VALUE = ready\n}\n");
    assert!(
        output.iter().any(|diagnostic| diagnostic.code == "L0202"),
        "{output:#?}"
    );
}

#[test]
fn writing_read_only_input_reports_l0303() {
    let output =
        diagnostics("module checks (input ready) {\n    always {\n        ready = 1\n    }\n}\n");
    assert!(
        output.iter().any(|diagnostic| diagnostic.code == "L0303"),
        "{output:#?}"
    );
}

#[test]
fn unresolved_body_signals_are_reported_without_width_cascades() {
    let db = AnalysisDatabase::default();
    let source = "module unresolved () {\n    sig result[8]\n    always {\n        result = missing + 1\n    }\n}\n";
    let parsed = parse(source);
    let module_ast = parsed
        .tree()
        .items()
        .find_map(|item| match item {
            ast::Item::Module(module) => Some(module),
            _ => None,
        })
        .unwrap();
    let body = module_ast.body().unwrap();
    let always = body
        .stats()
        .find_map(|stat| match stat {
            ast::Stat::Always(always) => Some(always),
            _ => None,
        })
        .unwrap();
    let assign = always
        .block()
        .unwrap()
        .statements()
        .find_map(|stat| match stat {
            ast::AlwaysStat::Assign(assign) => Some(assign),
            _ => None,
        })
        .unwrap();
    let mut evaluator_diagnostics = Vec::new();
    let scope = Scope::default();
    let right = assign.value().unwrap();
    let signal = right
        .syntax()
        .descendants()
        .find_map(ast::Signal::cast)
        .expect("right-hand expression contains the missing signal");
    assert_eq!(signal.names().next().unwrap().text(), "missing");
    let _ = lucid_analysis::eval::evaluate(&right, &scope, &mut evaluator_diagnostics);
    assert_eq!(evaluator_diagnostics.len(), 1, "{evaluator_diagnostics:#?}");
    let file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("check.luc"),
        source.to_owned(),
    );
    let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);
    let index = project_index(&db, project);
    let ModuleRef::Lucid(module) = index.module("unresolved").unwrap() else {
        panic!("expected a Lucid module")
    };
    let env = default_env(&db, project, module);
    let facts = check_module(&db, project, module, *env);
    assert_eq!(facts.writes.len(), 1, "{facts:#?}");
    let output = project_diagnostics(&db, project);
    assert_eq!(
        output
            .iter()
            .filter(|diagnostic| diagnostic.code == "L0110")
            .count(),
        1,
        "{output:#?}"
    );
    assert!(!output.iter().any(|diagnostic| diagnostic.code == "L0201"));
}

#[test]
fn repeat_loop_indices_cover_the_declared_dff_array_range() {
    let output = diagnostics(
        "module pipeline #(DEPTH ~ 3: DEPTH > 0) (input clk) {\n    .clk(clk) {\n        dff pipe[DEPTH]\n    }\n    always {\n        repeat(i, DEPTH-1) {\n            pipe.d[i+1] = pipe.q[i]\n        }\n    }\n}\n",
    );
    assert!(
        !output.iter().any(|diagnostic| diagnostic.code == "L0203"),
        "{output:#?}"
    );
}

#[test]
fn case_junk_reports_l0311() {
    let db = AnalysisDatabase::default();
    let source = "module m (input sel, output o) {\n    always {\n        case (sel) {\n            0: o = 0\n            default: o = 1\n            x\n        }\n    }\n}\n";
    let file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("case_junk.luc"),
        source.to_owned(),
    );
    let output = project_diagnostics(
        &db,
        Project::new(&db, vec![file], Vec::new(), Vec::new(), None),
    );
    assert!(
        output.iter().any(|diagnostic| diagnostic.code == "L0311"),
        "{output:#?}"
    );
}

#[test]
fn repeat_non_signal_loop_variable_reports_l0312() {
    let output = diagnostics(
        "module m (output o) {\n    always {\n        repeat(1, 2) {\n            o = 0\n        }\n    }\n}\n",
    );
    assert!(
        output.iter().any(|diagnostic| diagnostic.code == "L0312"),
        "{output:#?}"
    );
}

#[test]
fn case_rejects_non_simple_selector_and_non_constant_or_non_simple_or_too_wide_values() {
    let non_simple_sel = diagnostics(
        "module m (input sel[2][2], output o) {\n    always {\n        case (sel) {\n            default: o = 0\n        }\n    }\n}\n",
    );
    assert!(
        non_simple_sel.iter().any(|d| d.code == "L0201"),
        "{non_simple_sel:#?}"
    );

    let non_const_val = diagnostics(
        "module m (input sel[4], input dyn[4], output o) {\n    always {\n        case (sel) {\n            dyn: o = 1\n            default: o = 0\n        }\n    }\n}\n",
    );
    assert!(
        non_const_val.iter().any(|d| d.code == "L0202"),
        "{non_const_val:#?}"
    );

    let non_simple_val = diagnostics(
        "module m (input sel[4], output o) {\n    always {\n        case (sel) {\n            {2b0, 2b1}: o = 1\n            default: o = 0\n        }\n    }\n}\n",
    );
    assert!(
        non_simple_val.iter().any(|d| d.code == "L0201"),
        "{non_simple_val:#?}"
    );

    let wider_val = diagnostics(
        "module m (input sel[2], output o) {\n    always {\n        case (sel) {\n            4d3: o = 1\n            default: o = 0\n        }\n    }\n}\n",
    );
    assert!(
        wider_val.iter().any(|d| d.code == "L0201"),
        "{wider_val:#?}"
    );
}

#[test]
fn repeat_validates_negative_zero_count_and_zero_step() {
    let neg_count = diagnostics(
        "module m (output o) {\n    always {\n        o = 0\n        repeat(i, -1) {\n            o = i[0]\n        }\n    }\n}\n",
    );
    assert!(
        neg_count.iter().any(|d| d.code == "L0202"),
        "{neg_count:#?}"
    );

    let zero_count = diagnostics(
        "module m (output o[4]) {\n    always {\n        o = 0\n        repeat(i, 0) {\n            o[99] = 1\n        }\n    }\n}\n",
    );
    assert!(
        !zero_count.iter().any(|d| d.code == "L0203"),
        "{zero_count:#?}"
    );

    let zero_step = diagnostics(
        "module m (output o) {\n    always {\n        repeat(i, 2, 0, 0) {\n            o = i[0]\n        }\n    }\n}\n",
    );
    assert!(
        zero_step.iter().any(|d| d.code == "L0202"),
        "{zero_step:#?}"
    );
}

#[test]
fn always_local_sig_scoping_and_initialization() {
    let valid = diagnostics(
        "module m (input a[4], output o[4]) {\n    always {\n        sig tmp[4] = a\n        o = tmp\n    }\n}\n",
    );
    assert!(valid.is_empty(), "{valid:#?}");

    let leaked = diagnostics(
        "module m (input a, output o) {\n    always {\n        if (a) {\n            sig inner = a\n            o = inner\n        } else {\n            o = inner\n        }\n    }\n}\n",
    );
    assert!(leaked.iter().any(|d| d.code == "L0110"), "{leaked:#?}");
}

#[test]
fn timing_attributes_validate_placement_and_endpoints() {
    let valid = diagnostics(
        "\
#[cdc_max_delay(src_reg -> dst_reg[0])]
#[false_path(in_sig -> dst_reg)]
module m (input clk, input in_sig, output o) {
    .clk(clk) {
        dff src_reg
        #[async_reg]
        dff dst_reg[2]
    }
    always {
        src_reg.d = in_sig
        dst_reg.d[0] = src_reg.q
        dst_reg.d[1] = dst_reg.q[0]
        o = dst_reg.q[1]
    }
}
",
    );
    assert!(valid.is_empty(), "{valid:#?}");

    let unknown_endpoint = diagnostics(
        "\
#[cdc_max_delay(missing -> dst_reg)]
module m (input clk, output o) {
    .clk(clk) {
        dff dst_reg
    }
    always {
        dst_reg.d = 0
        o = dst_reg.q
    }
}
",
    );
    assert!(
        unknown_endpoint.iter().any(|d| d.code == "L0305"),
        "{unknown_endpoint:#?}"
    );

    let misplaced_async_reg = diagnostics(
        "\
#[async_reg]
module m (output o) {
    always {
        o = 0
    }
}
",
    );
    assert!(
        misplaced_async_reg.iter().any(|d| d.code == "L0305"),
        "{misplaced_async_reg:#?}"
    );
}

#[test]
fn dff_init_truncation_respects_known_constant_value_width() {
    let diags = diagnostics(
        "\
module m #(
    RAM_WIDTH = 36,
    PAGE_WORDS = 16
) (
    input clk,
    output o[10],
    output bad[4]
) {
    const PAGE_BITS = PAGE_WORDS * RAM_WIDTH
    const PAGE_BIT_W = $clog2(PAGE_BITS + 1)
    const NEG_RAM_WIDTH = 1024 - RAM_WIDTH
    const TOO_WIDE = 300

    .clk(clk) {
        dff page_bits_left[PAGE_BIT_W](#INIT(PAGE_BITS))
        dff tok_m_rw[10](#INIT(NEG_RAM_WIDTH))
        dff truncated_const[4](#INIT(TOO_WIDE))
    }

    always {
        page_bits_left.d = page_bits_left.q
        tok_m_rw.d = tok_m_rw.q
        truncated_const.d = truncated_const.q
        o = page_bits_left.q | tok_m_rw.q
        bad = truncated_const.q
    }
}
",
    );
    let warnings: Vec<_> = diags
        .iter()
        .filter(|d| d.severity == Severity::Warning && d.code == "L0205")
        .collect();
    assert_eq!(warnings.len(), 1, "{diags:#?}");
    assert!(
        warnings[0].message.contains("DFF '#INIT' value")
            && warnings[0].message.contains("will be truncated"),
        "{}",
        warnings[0].message
    );
    assert!(
        diags.iter().all(|d| d.severity != Severity::Error),
        "{diags:#?}"
    );
}

#[test]
fn missing_dff_suffix_suggests_q_for_reads_and_d_for_writes() {
    let diags = diagnostics(
        "\
module child (input a[8], output b[8]) {
    always {
        b = a
    }
}
module top (input clk, output out[8]) {
    struct pkt { val[8] }
    .clk(clk) {
        dff count[8]
        dff arr[4][8]
        dff idx[2]
        dff p<pkt>
        dff sink[8]
        dff src[8] (.d(count), .q(sink))
    }
    child u (.a(count), .b(sink))
    always {
        count = 8d1
        arr[idx] = p.val
        p.val = arr[idx]
        out = count + src.q + u.b
    }
}
",
    );
    let dff_diags: Vec<_> = diags.iter().filter(|d| d.code == "L0115").collect();
    let msgs: Vec<&str> = dff_diags.iter().map(|d| d.message.as_str()).collect();
    assert!(
        msgs.iter()
            .any(|m| m.contains("Use 'count.d' to write to the DFF.")),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("Use 'count.q' to read the DFF's value.")),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("Use 'arr.d' to write to the DFF.")),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("Use 'arr.q' to read the DFF's value.")),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("Use 'idx.q' to read the DFF's value.")),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("Use 'p.d' to write to the DFF.")),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("Use 'p.q' to read the DFF's value.")),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("Use 'sink.d' to write to the DFF.")),
        "{msgs:#?}"
    );
}
