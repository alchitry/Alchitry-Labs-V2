use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use lucid_analysis::{
    AnalysisDatabase, LucidCompletion, LucidCompletionKind, Project, SourceFile, lucid_completions,
};
use text_size::TextSize;

fn completions_at_marker(files: &[(&str, &str)], active_index: usize) -> Vec<LucidCompletion> {
    let db = AnalysisDatabase::default();
    let mut source_files = Vec::new();
    let mut cursor_offset = None;
    for (index, (name, content)) in files.iter().enumerate() {
        let text = if index == active_index {
            let pos = content.find('|').expect("marker '|' in active file");
            cursor_offset = Some(TextSize::from(pos as u32));
            let mut stripped = String::with_capacity(content.len() - 1);
            stripped.push_str(&content[..pos]);
            stripped.push_str(&content[pos + 1..]);
            stripped
        } else {
            (*content).to_owned()
        };
        source_files.push(SourceFile::new(
            &db,
            FileId(index as u32),
            PathBuf::from(name),
            text,
        ));
    }
    let project = Project::new(&db, source_files.clone(), Vec::new(), Vec::new(), None);
    lucid_completions(
        &db,
        project,
        source_files[active_index],
        cursor_offset.unwrap(),
    )
}

fn labels(completions: &[LucidCompletion]) -> Vec<&str> {
    completions.iter().map(|c| c.label.as_str()).collect()
}

#[test]
fn body_and_always_start_contexts_offer_expected_keywords_and_modules() {
    let body = completions_at_marker(
        &[
            ("child.luc", "module child () {}\n"),
            ("top.luc", "module top () {\n    |\n}\n"),
        ],
        1,
    );
    let body_labels = labels(&body);
    assert!(body_labels.contains(&"child"), "{body:#?}");
    assert!(body_labels.contains(&"sig"), "{body:#?}");
    assert!(body_labels.contains(&"dff"), "{body:#?}");
    assert!(body_labels.contains(&"always"), "{body:#?}");

    let always_start = completions_at_marker(
        &[(
            "top.luc",
            "module top () {\n    always {\n        |\n    }\n}\n",
        )],
        0,
    );
    let start_labels = labels(&always_start);
    assert!(start_labels.contains(&"if"), "{always_start:#?}");
    assert!(start_labels.contains(&"case"), "{always_start:#?}");
    assert!(start_labels.contains(&"repeat"), "{always_start:#?}");
    assert!(start_labels.contains(&"sig"), "{always_start:#?}");
}

#[test]
fn write_read_constant_and_declaration_name_contexts_filter_candidates() {
    let base = "module top #(WIDTH = 8) (input din, output dout) {\n    const LIMIT = 4\n    sig local_sig\n    always {\n        ";

    let write = completions_at_marker(&[("top.luc", &format!("{base}d| = 0\n    }}\n}}\n"))], 0);
    let write_labels = labels(&write);
    assert!(write_labels.contains(&"dout"), "{write:#?}");
    assert!(!write_labels.contains(&"din"), "{write:#?}");
    assert!(!write_labels.contains(&"LIMIT"), "{write:#?}");

    let read = completions_at_marker(&[("top.luc", &format!("{base}dout = d|\n    }}\n}}\n"))], 0);
    let read_labels = labels(&read);
    assert!(read_labels.contains(&"din"), "{read:#?}");
    assert!(!read_labels.contains(&"dout"), "{read:#?}");

    let constant = completions_at_marker(
        &[(
            "top.luc",
            "module top #(WIDTH = 8) (input din) {\n    const OTHER = W|\n}\n",
        )],
        0,
    );
    let const_labels = labels(&constant);
    assert!(const_labels.contains(&"WIDTH"), "{constant:#?}");
    assert!(!const_labels.contains(&"din"), "{constant:#?}");

    let decl_name =
        completions_at_marker(&[("top.luc", "module top () {\n    sig my_sig|\n}\n")], 0);
    assert!(decl_name.is_empty(), "{decl_name:#?}");
}

#[test]
fn connection_completions_cover_single_instance_assign_block_intersection_and_value_access() {
    let child_a =
        "module child_a #(SHARED = 1, ONLY_A = 2) (input clk, input in_a, output out_a) {}\n";
    let child_b = "module child_b #(SHARED = 1, ONLY_B = 2) (input clk, input in_b) {}\n";

    let single_port = completions_at_marker(
        &[
            ("a.luc", child_a),
            ("top.luc", "module top () {\n    child_a u (.|clk)\n}\n"),
        ],
        1,
    );
    let single_port_labels = labels(&single_port);
    assert!(single_port_labels.contains(&"clk"), "{single_port:#?}");
    assert!(single_port_labels.contains(&"in_a"), "{single_port:#?}");
    assert!(single_port_labels.contains(&"out_a"), "{single_port:#?}");

    let single_param = completions_at_marker(
        &[
            ("a.luc", child_a),
            ("top.luc", "module top () {\n    child_a u (#|SHARED)\n}\n"),
        ],
        1,
    );
    let single_param_labels = labels(&single_param);
    assert!(single_param_labels.contains(&"SHARED"), "{single_param:#?}");
    assert!(single_param_labels.contains(&"ONLY_A"), "{single_param:#?}");

    let block_port = completions_at_marker(
        &[
            ("a.luc", child_a),
            ("b.luc", child_b),
            (
                "top.luc",
                "module top () {\n    .|clk {\n        child_a a\n        child_b b\n    }\n}\n",
            ),
        ],
        2,
    );
    assert_eq!(labels(&block_port), vec!["clk"]);

    let block_param = completions_at_marker(
        &[
            ("a.luc", child_a),
            ("b.luc", child_b),
            (
                "top.luc",
                "module top () {\n    #|SHARED {\n        child_a a\n        child_b b\n    }\n}\n",
            ),
        ],
        2,
    );
    assert_eq!(labels(&block_param), vec!["SHARED"]);

    let output_value = completions_at_marker(
        &[
            ("a.luc", child_a),
            (
                "top.luc",
                "module top (input din, output dout) {\n    child_a u (.out_a(d|))\n}\n",
            ),
        ],
        1,
    );
    let out_val_labels = labels(&output_value);
    assert!(out_val_labels.contains(&"dout"), "{output_value:#?}");
    assert!(!out_val_labels.contains(&"din"), "{output_value:#?}");
}

#[test]
fn dot_qualified_struct_members_work_on_signals_and_indexed_arrays() {
    let direct = completions_at_marker(
        &[(
            "top.luc",
            "module top (output o[8]) {\n    struct color { red[8], green[8] }\n    sig s<color>\n    always {\n        o = s.|\n    }\n}\n",
        )],
        0,
    );
    let direct_labels = labels(&direct);
    assert!(direct_labels.contains(&"red"), "{direct:#?}");
    assert!(direct_labels.contains(&"green"), "{direct:#?}");
    assert!(
        direct
            .iter()
            .all(|c| c.kind == LucidCompletionKind::StructMember)
    );

    let indexed = completions_at_marker(
        &[(
            "top.luc",
            "global Bus { struct packet { addr[8], data[8] } }\nmodule top (output o[8]) {\n    sig arr[4]<Bus.packet>\n    always {\n        o = arr[0].|\n    }\n}\n",
        )],
        0,
    );
    let indexed_labels = labels(&indexed);
    assert!(indexed_labels.contains(&"addr"), "{indexed:#?}");
    assert!(indexed_labels.contains(&"data"), "{indexed:#?}");
}

#[test]
fn dff_and_instance_port_completions_respect_read_and_write_access() {
    let source_write = "module child (input cin, output cout) {}\nmodule top (input clk) {\n    dff reg (.clk(clk))\n    child u\n    always {\n        r| = 0\n    }\n}\n";
    let dff_write = completions_at_marker(&[("top.luc", source_write)], 0);
    let dw_labels = labels(&dff_write);
    assert!(dw_labels.contains(&"reg.d"), "{dff_write:#?}");
    assert!(!dw_labels.contains(&"reg.q"), "{dff_write:#?}");

    let source_read = "module child (input cin, output cout) {}\nmodule top (input clk, output o) {\n    dff reg (.clk(clk))\n    child u\n    always {\n        o = r|\n    }\n}\n";
    let dff_read = completions_at_marker(&[("top.luc", source_read)], 0);
    let dr_labels = labels(&dff_read);
    assert!(dr_labels.contains(&"reg.q"), "{dff_read:#?}");
    assert!(!dr_labels.contains(&"reg.d"), "{dff_read:#?}");

    let inst_write = completions_at_marker(
        &[(
            "top.luc",
            "module child (input cin, output cout) {}\nmodule top () {\n    child u\n    always {\n        u.| = 0\n    }\n}\n",
        )],
        0,
    );
    assert_eq!(labels(&inst_write), vec!["cin"]);

    let inst_read = completions_at_marker(
        &[(
            "top.luc",
            "module child (input cin, output cout) {}\nmodule top (output o) {\n    child u\n    always {\n        o = u.|\n    }\n}\n",
        )],
        0,
    );
    assert_eq!(labels(&inst_read), vec!["cout"]);
}

#[test]
fn enum_completions_expand_variants_except_inside_width() {
    let variants = completions_at_marker(
        &[(
            "top.luc",
            "module top (output o[2]) {\n    enum State { IDLE, RUN }\n    always {\n        o = St|\n    }\n}\n",
        )],
        0,
    );
    let v_labels = labels(&variants);
    assert!(v_labels.contains(&"State.IDLE"), "{variants:#?}");
    assert!(v_labels.contains(&"State.RUN"), "{variants:#?}");

    let in_width = completions_at_marker(
        &[(
            "top.luc",
            "module top () {\n    enum State { IDLE, RUN }\n    sig s[$width(St|)]\n}\n",
        )],
        0,
    );
    let w_labels = labels(&in_width);
    assert!(w_labels.contains(&"State"), "{in_width:#?}");
    assert!(!w_labels.contains(&"State.IDLE"), "{in_width:#?}");
}

#[test]
fn scoped_always_local_sig_and_repeat_variable_appear_only_in_scope() {
    let inside = completions_at_marker(
        &[(
            "top.luc",
            "module top (output o[8]) {\n    always {\n        sig temp_val[8] = 0\n        repeat(idx_var, 4) {\n            o = t|\n        }\n    }\n}\n",
        )],
        0,
    );
    assert!(labels(&inside).contains(&"temp_val"), "{inside:#?}");

    let inside_repeat = completions_at_marker(
        &[(
            "top.luc",
            "module top (output o[8]) {\n    always {\n        repeat(idx_var, 4) {\n            o = idx|\n        }\n    }\n}\n",
        )],
        0,
    );
    assert!(
        labels(&inside_repeat).contains(&"idx_var"),
        "{inside_repeat:#?}"
    );

    let outside_repeat = completions_at_marker(
        &[(
            "top.luc",
            "module top (output o[8]) {\n    always {\n        repeat(idx_var, 4) {\n            o = 0\n        }\n        o = idx|\n    }\n}\n",
        )],
        0,
    );
    assert!(
        !labels(&outside_repeat).contains(&"idx_var"),
        "{outside_repeat:#?}"
    );
}
