use super::{
    brackets::matching_bracket_pair,
    folding::{lucid_fold_ranges, python_fold_ranges, sv_fold_ranges, tcl_fold_ranges},
    highlight::{
        AlchitryHighlighter, acf_tokens, generic_tokens, highlight_code_block, highlighter_factory,
        lucid_tokens, pcf_tokens, sdc_tokens, sv_tokens, xdc_tokens,
    },
    lsp::{
        completion_item_with_edit, format_hover, fuzzy_completion_highlights, is_completion_trigger,
    },
};
use gpui_kit::{
    HighlightStyle,
    base::input::{FoldRange, HighlightStyleResolver, InputHighlighter},
};

struct NoStyles;

impl HighlightStyleResolver for NoStyles {
    fn style(&self, _: &str) -> Option<HighlightStyle> {
        None
    }
}

fn assert_ranges_cover_text(source: &str, tokens: Vec<(std::ops::Range<usize>, &'static str)>) {
    let highlighter = AlchitryHighlighter {
        language: "lucid".into(),
        source: source.to_owned(),
        tokens,
        cached_folds: None,
    };
    let styles = highlighter.styles(&(0..source.len()), &NoStyles);
    assert_eq!(styles.first().map(|(range, _)| range.start), Some(0));
    assert_eq!(
        styles.last().map(|(range, _)| range.end),
        Some(source.len())
    );
    assert!(
        styles
            .windows(2)
            .all(|pair| pair[0].0.end == pair[1].0.start)
    );
}

#[test]
fn completion_edits_replace_only_the_identifier_after_a_dot() {
    let completion = alchitry_project::WorkspaceCompletion {
        label: "output".to_owned(),
        kind: alchitry_project::CompletionKind::Port,
        detail: None,
        insert_text: None,
    };
    let item = completion_item_with_edit(&completion, "inst.ou", "inst.ou".len()).unwrap();
    let Some(lsp_types::CompletionTextEdit::Edit(edit)) = item.text_edit else {
        panic!("expected a completion text edit");
    };
    assert_eq!(edit.range.start.character, 5);
    assert_eq!(edit.range.end.character, 7);
    assert_eq!(edit.new_text, "output");
    assert_eq!(item.filter_text.as_deref(), Some("output"));

    let unicode_text = "😀inst.ou";
    let item = completion_item_with_edit(&completion, unicode_text, unicode_text.len()).unwrap();
    let Some(lsp_types::CompletionTextEdit::Edit(edit)) = item.text_edit else {
        panic!("expected a completion text edit");
    };
    assert_eq!(edit.range.start.character, 7);
}

#[test]
fn completion_edits_replace_sv_backtick_and_dollar_prefixes() {
    let macro_comp = alchitry_project::WorkspaceCompletion {
        label: "`define".to_owned(),
        kind: alchitry_project::CompletionKind::Keyword,
        detail: None,
        insert_text: None,
    };
    let macro_item = completion_item_with_edit(&macro_comp, "`de", "`de".len()).unwrap();
    let Some(lsp_types::CompletionTextEdit::Edit(macro_edit)) = macro_item.text_edit else {
        panic!("expected macro edit");
    };
    assert_eq!(macro_edit.range.start.character, 0);
    assert_eq!(macro_edit.range.end.character, 3);
    assert_eq!(macro_edit.new_text, "`define");

    let sys_comp = alchitry_project::WorkspaceCompletion {
        label: "$clog2".to_owned(),
        kind: alchitry_project::CompletionKind::Signal,
        detail: None,
        insert_text: None,
    };
    let sys_item = completion_item_with_edit(&sys_comp, "x = $cl", "x = $cl".len()).unwrap();
    let Some(lsp_types::CompletionTextEdit::Edit(sys_edit)) = sys_item.text_edit else {
        panic!("expected system fn edit");
    };
    assert_eq!(sys_edit.range.start.character, 4);
    assert_eq!(sys_edit.range.end.character, 7);
    assert_eq!(sys_edit.new_text, "$clog2");
}

#[test]
fn completion_highlights_fuzzy_characters_and_member_suffixes() {
    let item = lsp_types::CompletionItem {
        label: "counter".to_owned(),
        ..lsp_types::CompletionItem::default()
    };
    assert_eq!(
        fuzzy_completion_highlights("cntr", &item),
        vec![0..1, 3..5, 6..7]
    );

    let member = lsp_types::CompletionItem {
        label: "child_output".to_owned(),
        ..lsp_types::CompletionItem::default()
    };
    assert_eq!(fuzzy_completion_highlights("inst.ou", &member), vec![6..8]);
}

#[test]
fn completion_triggers_follow_identifier_characters_and_member_delimiters() {
    for character in ["a", "_", ".", ":", "#", "`", "$"] {
        assert!(is_completion_trigger(character));
    }
    for character in [" ", "=", "+"] {
        assert!(!is_completion_trigger(character));
    }
}

#[test]
fn lucid_and_acf_token_ranges_cover_unicode_text_without_byte_drift() {
    let lucid = "module top () { // 😀\n    sig ready\n}\n";
    let tokens = lucid_tokens(lucid);
    assert_ranges_cover_text(lucid, tokens.clone());
    let emoji = lucid.find("😀").unwrap();
    assert!(
        tokens
            .iter()
            .any(|(range, kind)| *kind == "comment" && range.start <= emoji && emoji < range.end)
    );

    let acf = "// pin mapping 😀\npin A1 { LOC = \"P1\"; }\n";
    assert_ranges_cover_text(acf, acf_tokens(acf));
}

#[test]
fn systemverilog_lexer_classifies_tokens() {
    let sv_text = "`timescale 1ns/1ps\n(* ASYNC_REG = \"TRUE\" *)\nmodule Top; localparam int ALL_CAPS = 4'd15; logic ready; always @(*) begin assert (ready == 1'b1) else $error(\"bad\"); $finish; end endmodule";
    let system_verilog = sv_tokens(sv_text);
    assert_ranges_cover_text(sv_text, system_verilog.clone());
    let sv_kind = |needle: &str| {
        let start = sv_text.find(needle).unwrap();
        system_verilog
            .iter()
            .find(|(range, _)| range.start == start)
            .map(|(_, kind)| *kind)
    };
    assert_eq!(sv_kind("`timescale"), Some("namespace"));
    assert_eq!(sv_kind("ASYNC_REG"), Some("annotation"));
    assert_eq!(sv_kind("module"), Some("module"));
    assert_eq!(sv_kind("ALL_CAPS"), None);
    assert_eq!(sv_kind("logic"), Some("declaration"));
    assert_eq!(sv_kind("always"), Some("keyword"));
    assert_ne!(sv_kind("(*)"), Some("annotation"));
    assert_eq!(sv_kind("assert"), Some("keyword"));
    assert_eq!(sv_kind("4'd15"), Some("number"));
    assert_eq!(sv_kind("$error"), Some("function"));
    assert_eq!(sv_kind("\"bad\""), Some("string"));
    assert_eq!(sv_kind("$finish"), Some("function"));
    assert_eq!(sv_kind("ready"), None);
}

#[test]
fn systemverilog_folding_and_block_bracket_matching_handle_sv_constructs() {
    let sv = concat!(
        "`ifdef USE_A\n",                                // 0
        "package demo_pkg;\n",                           // 1
        "    import \"DPI-C\" function int helper();\n", // 2 (prototype: must not open a fold)
        "    extern function void proto();\n",           // 3 (prototype: must not open a fold)
        "    localparam int N = 4;\n",                   // 4
        "endpackage\n",                                  // 5
        "`endif\n",                                      // 6
        "module top #(\n",                               // 7
        "    parameter int W = 8\n",                     // 8
        ") (\n",                                         // 9
        "    input logic clk\n",                         // 10
        ");\n",                                          // 11
        "    sub #(\n",                                  // 12
        "        .W(W)\n",                               // 13
        "    ) u_sub (\n",                               // 14
        "        .clk(clk)\n",                           // 15
        "    );\n",                                      // 16
        "    always_comb begin\n",                       // 17
        "        // begin ignored in comment\n",         // 18
        "        casez (clk)\n",                         // 19
        "            default: ;\n",                      // 20
        "        endcase\n",                             // 21
        "    end\n",                                     // 22
        "    initial fork\n",                            // 23
        "        #1;\n",                                 // 24
        "    join_none\n",                               // 25
        "endmodule\n",                                   // 26
    );

    let folds = sv_fold_ranges(sv);
    assert!(
        folds.contains(&FoldRange::new(0, 6)),
        "expected `ifdef fold: {folds:?}"
    );
    assert!(
        folds.contains(&FoldRange::new(1, 5)),
        "expected package fold: {folds:?}"
    );
    assert!(
        folds.contains(&FoldRange::new(7, 26)),
        "expected module fold: {folds:?}"
    );
    assert!(
        folds.contains(&FoldRange::new(9, 11)),
        "expected port-list (...) fold: {folds:?}"
    );
    assert!(
        folds.contains(&FoldRange::new(12, 14)),
        "expected #(...) fold: {folds:?}"
    );
    assert!(
        folds.contains(&FoldRange::new(14, 16)),
        "expected instantiation (...) fold: {folds:?}"
    );
    assert!(
        folds.contains(&FoldRange::new(17, 22)),
        "expected begin..end fold: {folds:?}"
    );
    assert!(
        folds.contains(&FoldRange::new(19, 21)),
        "expected casez..endcase fold: {folds:?}"
    );
    assert!(
        folds.contains(&FoldRange::new(23, 25)),
        "expected fork..join_none fold: {folds:?}"
    );
    assert!(
        !folds.iter().any(|f| f.start_line == 2 || f.start_line == 3),
        "DPI/extern prototypes must not open folds: {folds:?}"
    );

    // Keyword block bracket matching: begin/end, casez/endcase, fork/join_none.
    let begin_pos = sv.find("always_comb begin").unwrap() + "always_comb ".len();
    let end_pos = sv.find("    end\n").unwrap() + 4;
    assert_eq!(
        matching_bracket_pair("systemverilog", sv, begin_pos + 2),
        Some((begin_pos..begin_pos + 5, end_pos..end_pos + 3))
    );

    let casez_pos = sv.find("casez").unwrap();
    let endcase_pos = sv.find("endcase").unwrap();
    assert_eq!(
        matching_bracket_pair("systemverilog", sv, endcase_pos + 3),
        Some((casez_pos..casez_pos + 5, endcase_pos..endcase_pos + 7))
    );

    let fork_pos = sv.find("fork").unwrap();
    let join_pos = sv.find("join_none").unwrap();
    assert_eq!(
        matching_bracket_pair("systemverilog", sv, fork_pos),
        Some((fork_pos..fork_pos + 4, join_pos..join_pos + 9))
    );

    // Commented `begin` must NOT match.
    let comment_begin = sv.find("// begin").unwrap() + 3;
    assert_eq!(
        matching_bracket_pair("systemverilog", sv, comment_begin + 1),
        None
    );
}

#[test]
fn python_lexer_classifies_tokens() {
    let py_text = "def test_value(): return 42 # test";
    let python = generic_tokens(py_text, true);
    assert!(python.iter().any(|(_, kind)| *kind == "keyword"));
    assert!(python.iter().any(|(_, kind)| *kind == "number"));
    assert!(python.iter().any(|(_, kind)| *kind == "comment"));
    let test_value = py_text.find("test_value").unwrap();
    assert!(!python.iter().any(|(range, _)| range.start == test_value));
}

#[test]
fn lucid_uses_labs_declaration_and_value_categories() {
    let text = "module top #(STAGES = 4) { input signed sig a; counter ctr(#DIV(1)); always { a = 1.5 + 2; } }";
    let tokens = lucid_tokens(text);
    let kind_for = |word: &str| {
        let start = text.find(word).unwrap();
        tokens
            .iter()
            .find(|(range, _)| range.start == start)
            .map(|(_, kind)| *kind)
    };
    assert_eq!(kind_for("module"), Some("module"));
    assert_eq!(kind_for("input"), Some("declaration"));
    assert_eq!(kind_for("signed"), Some("signed"));
    assert_eq!(kind_for("always"), Some("keyword"));
    assert_eq!(kind_for("1.5"), Some("real"));
    assert_eq!(kind_for("2"), Some("number"));
    assert_eq!(kind_for(";"), Some("punctuation"));
    assert_eq!(kind_for("#("), Some("operator"));
    assert_eq!(kind_for("#DIV"), Some("operator"));
    assert_eq!(kind_for("DIV"), Some("constant"));
    assert_eq!(kind_for("top"), None);
    assert_eq!(kind_for("a;"), None);
    assert_eq!(kind_for("counter"), None);
    assert_eq!(kind_for("ctr"), None);
}

#[test]
fn lucid_highlights_hls_keywords_contextually_without_affecting_rtl_names() {
    let hls_text = "#[backpressure]\nhls pipeline fir (signed fixed<8, 8> stream input x, mem c[4]) {\n    var acc[16] = 0\n    pipeline for (i, 4) {\n        par { acc = acc + c[i] }\n    }\n    while (acc > 0) { acc = acc - 1 }\n}\n";
    let hls_tokens = lucid_tokens(hls_text);
    assert_ranges_cover_text(hls_text, hls_tokens.clone());
    let hls_kind_at = |offset: usize| {
        hls_tokens
            .iter()
            .find(|(range, _)| range.start == offset)
            .map(|(_, kind)| *kind)
    };
    assert_eq!(hls_kind_at(hls_text.find("hls").unwrap()), Some("module"));
    let first_pipeline = hls_text.find("pipeline").unwrap();
    assert_eq!(hls_kind_at(first_pipeline), Some("module"));
    assert_eq!(hls_kind_at(hls_text.find("fixed").unwrap()), Some("signed"));
    assert_eq!(
        hls_kind_at(hls_text.find("stream").unwrap()),
        Some("declaration")
    );
    assert_eq!(
        hls_kind_at(hls_text.find("mem").unwrap()),
        Some("declaration")
    );
    assert_eq!(
        hls_kind_at(hls_text.find("var").unwrap()),
        Some("declaration")
    );
    let second_pipeline =
        hls_text[first_pipeline + 1..].find("pipeline").unwrap() + first_pipeline + 1;
    assert_eq!(hls_kind_at(second_pipeline), Some("keyword"));
    assert_eq!(hls_kind_at(hls_text.find("for").unwrap()), Some("keyword"));
    assert_eq!(hls_kind_at(hls_text.find("par").unwrap()), Some("keyword"));
    assert_eq!(
        hls_kind_at(hls_text.find("while").unwrap()),
        Some("keyword")
    );

    let rtl_text =
        "module pipeline (input clk) { sig var; sig mem; pipeline u_pipe(.clk(clk)); }\n";
    let rtl_tokens = lucid_tokens(rtl_text);
    let rtl_kind_for = |word: &str| {
        let start = rtl_text.find(word).unwrap();
        rtl_tokens
            .iter()
            .find(|(range, _)| range.start == start)
            .map(|(_, kind)| *kind)
    };
    assert_eq!(rtl_kind_for("module"), Some("module"));
    assert_eq!(rtl_kind_for("pipeline"), None);
    assert_eq!(rtl_kind_for("var"), None);
    assert_eq!(rtl_kind_for("mem"), None);
}

#[test]
fn acf_keeps_port_names_unhighlighted() {
    let text = "STANDARD(LVCMOS33), SIDE(TOP) { pin clk CLOCK FREQUENCY(100MHz); }";
    let tokens = acf_tokens(text);
    let kind_for = |word: &str| {
        let start = text.find(word).unwrap();
        tokens
            .iter()
            .find(|(range, _)| range.start == start)
            .map(|(_, kind)| *kind)
    };
    assert_eq!(kind_for("pin"), Some("declaration"));
    assert_eq!(kind_for("SIDE"), Some("keyword"));
    assert_eq!(kind_for("TOP"), Some("constant"));
    assert_eq!(kind_for("100MHz"), Some("number"));
    assert_eq!(kind_for("clk"), None);
    assert_eq!(kind_for("("), Some("operator"));
    assert_eq!(kind_for(")"), Some("operator"));
    assert_eq!(kind_for("{"), Some("operator"));
    assert_eq!(kind_for("}"), Some("operator"));
}

#[test]
fn lucid_bracket_matching_and_folding_cover_c_and_x_openers() {
    let text = "module top () {\n    always {\n        a = c{1,\n        2}\n    }\n}\n";
    let open = text.find("c{").unwrap();
    let close = text.find('}').unwrap();
    assert_eq!(
        matching_bracket_pair("lucid", text, open + 2),
        Some((open..open + 2, close..close + 1))
    );
    assert_eq!(
        matching_bracket_pair("lucid", text, close),
        Some((open..open + 2, close..close + 1))
    );

    let dup = "module top () {\n    always {\n        b = x{\n            1,\n            2\n        }\n    }\n}\n";
    let dup_open = dup.find("x{").unwrap();
    let dup_close = dup.find('}').unwrap();
    assert_eq!(
        matching_bracket_pair("lucid", dup, dup_open + 2),
        Some((dup_open..dup_open + 2, dup_close..dup_close + 1))
    );

    let folds = lucid_fold_ranges(dup);
    assert!(folds.contains(&FoldRange::new(2, 5)));
}

#[test]
fn matching_bracket_pair_highlights_c_and_x_openers_with_caret_inside() {
    let text = "module top () {\n    always {\n        a = c{1, 2}\n    }\n}\n";
    let open = text.find("c{").unwrap();
    let close = text.find('}').unwrap();
    // A caret between `c` and `{` still highlights the pair.
    assert_eq!(
        matching_bracket_pair("lucid", text, open + 1),
        Some((open..open + 2, close..close + 1))
    );

    let dup = "module top () {\n    always {\n        b = x{1, 2}\n    }\n}\n";
    let dup_open = dup.find("x{").unwrap();
    let dup_close = dup.find('}').unwrap();
    assert_eq!(
        matching_bracket_pair("lucid", dup, dup_open + 1),
        Some((dup_open..dup_open + 2, dup_close..dup_close + 1))
    );

    // Single-character brackets are unaffected: the caret between `(` and `)`
    // still matches from either side.
    let parens = "module top () {\n    always {\n        led = clk\n    }\n}\n";
    let open_paren = parens.find('(').unwrap();
    let close_paren = parens.find(')').unwrap();
    assert_eq!(
        matching_bracket_pair("lucid", parens, open_paren + 1),
        Some((open_paren..open_paren + 1, close_paren..close_paren + 1))
    );
}

#[test]
fn lucid_fold_ranges_cover_module_port_declaration_section() {
    let text = "module top (\n    input clk,\n    output led\n) {\n    always {\n        led = clk\n    }\n}\n";
    let folds = lucid_fold_ranges(text);
    // The port list folds from the `module top (` line down to the `)` line.
    assert!(folds.contains(&FoldRange::new(0, 3)));
    // The module body still folds as before.
    assert!(folds.contains(&FoldRange::new(4, 6)));

    // A port list after a parameter list folds from its own `(` line (the
    // parameter list folds separately), and a single-line port list is not a
    // fold candidate at all.
    let with_params =
        "module top #(\n    W = 8\n) (\n    input clk,\n    output led\n) {\n    led = clk\n}\n";
    let param_folds = lucid_fold_ranges(with_params);
    assert!(param_folds.contains(&FoldRange::new(2, 5)));
    assert!(param_folds.contains(&FoldRange::new(0, 2)));

    let single = "module top (input clk) {\n    led = clk\n}\n";
    assert_eq!(
        lucid_fold_ranges(single),
        vec![FoldRange::new(0, 2)],
        "only the module body folds when the port list is on one line"
    );
}

#[test]
fn lucid_fold_ranges_cover_module_instantiation_port_connections() {
    let text = concat!(
        "module top (input clk) {\n",
        "    mig_wrapper mig (\n",
        "        .ddr3_dq(ddr3_dq),\n",
        "        .sys_rst(!clk_wiz.locked), // reset when clk_wiz isn't locked\n",
        "        .clk_ref(clk_wiz.clk_200)\n",
        "    )\n",
        "    led = clk\n",
        "}\n",
    );
    let folds = lucid_fold_ranges(text);
    // The port connection list folds from the `mig (` line down to `)`.
    assert!(folds.contains(&FoldRange::new(1, 5)));
    // The module body still folds as before.
    assert!(folds.contains(&FoldRange::new(0, 7)));

    // Single-line port connections are not a fold candidate.
    let single = "module top (input clk) {\n    wrapper mig (.clk(clk))\n    led = clk\n}\n";
    assert_eq!(
        lucid_fold_ranges(single),
        vec![FoldRange::new(0, 3)],
        "only the module body folds when the connection list is on one line"
    );
}

#[test]
fn lucid_fold_ranges_cover_module_parameter_declarations() {
    let text = concat!(
        "module top #(\n",
        "    W = 8,\n",
        "    D: D > 0\n",
        ") (\n",
        "    input clk\n",
        ") {\n",
        "    led = clk\n",
        "}\n",
    );
    let folds = lucid_fold_ranges(text);
    // The parameter list folds from the `#(` line down to its `)` line.
    assert!(folds.contains(&FoldRange::new(0, 3)));
    // The port list and module body still fold as before.
    assert!(folds.contains(&FoldRange::new(3, 5)));
    assert!(folds.contains(&FoldRange::new(5, 7)));

    // A single-line parameter list is not a fold candidate.
    let single = "module top #(W = 8) (input clk) {\n    led = clk\n}\n";
    assert_eq!(
        lucid_fold_ranges(single),
        vec![FoldRange::new(0, 2)],
        "only the module body folds when the parameter list is on one line"
    );

    // Nested multiline parentheses inside a parameter list `#(...)` must not
    // be misclassified as a foldable module port list.
    let nested_param_expr = concat!(
        "module top #(\n",
        "    W = (\n",
        "        1 + 2\n",
        "    )\n",
        ") (\n",
        "    input clk\n",
        ") {\n",
        "    led = clk\n",
        "}\n",
    );
    let nested_folds = lucid_fold_ranges(nested_param_expr);
    assert!(nested_folds.contains(&FoldRange::new(0, 4)));
    assert!(nested_folds.contains(&FoldRange::new(4, 6)));
    assert!(nested_folds.contains(&FoldRange::new(6, 8)));
    assert!(
        !nested_folds.contains(&FoldRange::new(1, 3)),
        "nested parens inside `#(...)` should not create a fold range: {nested_folds:?}"
    );
}

#[test]
fn lucid_fold_ranges_cover_hls_pipeline_port_list() {
    let text = concat!(
        "#[backpressure]\n",
        "hls pipeline fir (\n",
        "    signed fixed<8, 8> stream input x,\n",
        "    signed fixed<8, 8> stream output y\n",
        ") {\n",
        "    y = x\n",
        "}\n",
    );
    let folds = lucid_fold_ranges(text);
    assert!(folds.contains(&FoldRange::new(1, 4)));
    assert!(folds.contains(&FoldRange::new(4, 6)));
}

#[test]
fn fold_ranges_cover_lucid_sv_and_python_blocks() {
    let lucid = "module top () {\n    always {\n        led = 0\n    }\n}\n";
    let lucid_folds = lucid_fold_ranges(lucid);
    assert_eq!(
        lucid_folds,
        vec![FoldRange::new(0, 4), FoldRange::new(1, 3)]
    );

    let sv = "module top;\n    always_comb begin\n        a = 1;\n    end\nendmodule\n";
    let sv_folds = sv_fold_ranges(sv);
    assert_eq!(sv_folds, vec![FoldRange::new(0, 4), FoldRange::new(1, 3)]);

    let py = "def test_case():\n    x = 1\n    return x\n";
    let py_folds = python_fold_ranges(py);
    assert_eq!(py_folds, vec![FoldRange::new(0, 2)]);
}

#[test]
fn matching_bracket_pair_handles_nested_and_ignores_comments_and_strings() {
    let lucid = "module top () { // (\n    sig x[8]\n    always { x = \"(\" }\n}\n";
    let open_paren = lucid.find('(').unwrap();
    let close_paren = lucid.find(')').unwrap();
    assert_eq!(
        matching_bracket_pair("lucid", lucid, open_paren),
        Some((open_paren..open_paren + 1, close_paren..close_paren + 1))
    );
    assert_eq!(
        matching_bracket_pair("lucid", lucid, close_paren + 1),
        Some((open_paren..open_paren + 1, close_paren..close_paren + 1))
    );

    let outer_open = lucid.find('{').unwrap();
    let outer_close = lucid.rfind('}').unwrap();
    assert_eq!(
        matching_bracket_pair("lucid", lucid, outer_open),
        Some((outer_open..outer_open + 1, outer_close..outer_close + 1))
    );

    let string_paren = lucid.rfind('(').unwrap();
    assert_eq!(matching_bracket_pair("lucid", lucid, string_paren), None);
}

#[test]
fn matching_bracket_pair_prefers_inner_then_left_bracket() {
    // (|()) prefers the inner opening bracket on the right.
    assert_eq!(
        matching_bracket_pair("lucid", "(())", 1),
        Some((1..2, 2..3))
    );
    // (()|) prefers the inner closing bracket on the left.
    assert_eq!(
        matching_bracket_pair("lucid", "(())", 3),
        Some((1..2, 2..3))
    );
    // ()|() prefers the left pair.
    assert_eq!(
        matching_bracket_pair("lucid", "()()", 2),
        Some((0..1, 1..2))
    );
    // (|) and the outer edges still match.
    assert_eq!(matching_bracket_pair("lucid", "()", 1), Some((0..1, 1..2)));
    assert_eq!(
        matching_bracket_pair("lucid", "(())", 0),
        Some((0..1, 3..4))
    );
    assert_eq!(
        matching_bracket_pair("lucid", "(())", 4),
        Some((0..1, 3..4))
    );
    // An unmatched neighbour falls back to the matched one.
    assert_eq!(matching_bracket_pair("lucid", "]()", 1), Some((1..2, 2..3)));
}

#[test]
fn matching_bracket_pair_handles_angle_brackets_on_struct_types_and_ignores_comparisons() {
    let lucid = "module top () {\n    sig s<Types.packet>\n    always {\n        if (1 < 2 && 3 > 1) {\n            s = <Types.packet>(.valid(1))\n        }\n    }\n}\n";
    let open_angle = lucid.find('<').unwrap();
    let close_angle = lucid.find('>').unwrap();
    assert_eq!(
        matching_bracket_pair("lucid", lucid, open_angle),
        Some((open_angle..open_angle + 1, close_angle..close_angle + 1))
    );
    assert_eq!(
        matching_bracket_pair("lucid", lucid, close_angle + 1),
        Some((open_angle..open_angle + 1, close_angle..close_angle + 1))
    );

    let cmp_lt = lucid.find("1 < 2").unwrap() + 2;
    assert_eq!(matching_bracket_pair("lucid", lucid, cmp_lt), None);
    let cmp_gt = lucid.find("3 > 1").unwrap() + 2;
    assert_eq!(matching_bracket_pair("lucid", lucid, cmp_gt), None);
}

#[test]
fn xdc_tokens_classify_constraints_and_properties() {
    assert!(highlighter_factory()("xdc").is_some());
    let xdc = concat!(
        "# Clock & pin constraints 😀\n",
        "set_property -dict { PACKAGE_PIN N14 IOSTANDARD LVCMOS33 } [get_ports {clk}]\n",
        "set_property BITSTREAM.GENERAL.COMPRESS TRUE [current_design]\n",
        "create_clock -name \"clk_100\" -period 10.000 [get_ports $clk_port]\n",
    );
    let xdc_toks = xdc_tokens(xdc);
    assert_ranges_cover_text(xdc, xdc_toks.clone());
    let xdc_kind = |needle: &str| {
        let start = xdc.find(needle).unwrap();
        xdc_toks
            .iter()
            .find(|(range, _)| range.start == start)
            .map(|(_, kind)| *kind)
    };
    assert_eq!(xdc_kind("# Clock"), Some("comment"));
    assert_eq!(xdc_kind("set_property"), Some("keyword"));
    assert_eq!(xdc_kind("-dict"), Some("declaration"));
    assert_eq!(xdc_kind("PACKAGE_PIN"), Some("type"));
    assert_eq!(xdc_kind("LVCMOS33"), Some("constant"));
    assert_eq!(xdc_kind("get_ports"), Some("function"));
    assert_eq!(xdc_kind("BITSTREAM.GENERAL.COMPRESS"), Some("type"));
    assert_eq!(xdc_kind("TRUE"), Some("constant"));
    assert_eq!(xdc_kind("current_design"), Some("function"));
    assert_eq!(xdc_kind("create_clock"), Some("keyword"));
    assert_eq!(xdc_kind("\"clk_100\""), Some("string"));
    assert_eq!(xdc_kind("10.000"), Some("real"));
    assert_eq!(xdc_kind("$clk_port"), Some("namespace"));
    assert_eq!(xdc_kind("clk}"), None);

    let styles = highlight_code_block("xdc", "set_property PACKAGE_PIN N14 [get_ports clk]");
    assert!(styles.iter().any(|(_, style)| style.color.is_some()));
}

#[test]
fn pcf_tokens_classify_io_and_frequency_directives() {
    assert!(highlighter_factory()("pcf").is_some());
    let pcf = concat!(
        "# Lattice PCF 😀\n",
        "set_io --warn-no-port -pullup yes -io_std SB_LVCMOS led[0] J11\n",
        "set_frequency clk 100.0\n",
        "set_location my_cell 1 2 0\n",
    );
    let pcf_toks = pcf_tokens(pcf);
    assert_ranges_cover_text(pcf, pcf_toks.clone());
    let pcf_kind = |needle: &str| {
        let start = pcf.find(needle).unwrap();
        pcf_toks
            .iter()
            .find(|(range, _)| range.start == start)
            .map(|(_, kind)| *kind)
    };
    assert_eq!(pcf_kind("# Lattice"), Some("comment"));
    assert_eq!(pcf_kind("set_io"), Some("keyword"));
    assert_eq!(pcf_kind("--warn-no-port"), Some("declaration"));
    assert_eq!(pcf_kind("-pullup"), Some("declaration"));
    assert_eq!(pcf_kind("yes"), Some("constant"));
    assert_eq!(pcf_kind("SB_LVCMOS"), Some("constant"));
    assert_eq!(pcf_kind("led"), None);
    assert_eq!(pcf_kind("J11"), None);
    assert_eq!(pcf_kind("set_frequency"), Some("keyword"));
    assert_eq!(pcf_kind("100.0"), Some("real"));
    assert_eq!(pcf_kind("set_location"), Some("keyword"));
    assert_eq!(pcf_kind("1 2"), Some("number"));

    let styles = highlight_code_block("pcf", "set_io clk P7");
    assert!(styles.iter().any(|(_, style)| style.color.is_some()));
}

#[test]
fn sdc_tokens_classify_timing_constraints() {
    assert!(highlighter_factory()("sdc").is_some());
    let sdc = concat!(
        "# Timing constraints 😀\n",
        "create_clock -name clk -period 10.0 [get_ports {clk}]\n",
        "set_false_path -from [get_ports rst_n] -to [all_registers]\n",
        "set_input_delay -clock clk -min -0.5 [get_ports data]\n",
    );
    let sdc_toks = sdc_tokens(sdc);
    assert_ranges_cover_text(sdc, sdc_toks.clone());
    let sdc_kind = |needle: &str| {
        let start = sdc.find(needle).unwrap();
        sdc_toks
            .iter()
            .find(|(range, _)| range.start == start)
            .map(|(_, kind)| *kind)
    };
    assert_eq!(sdc_kind("# Timing"), Some("comment"));
    assert_eq!(sdc_kind("create_clock"), Some("keyword"));
    assert_eq!(sdc_kind("-period"), Some("declaration"));
    assert_eq!(sdc_kind("10.0"), Some("real"));
    assert_eq!(sdc_kind("get_ports"), Some("function"));
    assert_eq!(sdc_kind("set_false_path"), Some("keyword"));
    assert_eq!(sdc_kind("all_registers"), Some("function"));
    assert_eq!(sdc_kind("-0.5"), Some("real"));

    let styles = highlight_code_block("sdc", "create_clock -period 10 [get_ports clk]");
    assert!(styles.iter().any(|(_, style)| style.color.is_some()));
}

#[test]
fn hover_formats_signal_declaration_as_lucid_markdown() {
    use alchitry_project::{FileRole, Workspace};
    use lsp_types::{HoverContents, MarkupKind};
    use text_size::TextSize;

    let top_text = "module alchitry_top (input clk, output led[8]) {\n    sig my_sig[8]\n    always {\n        my_sig = 0\n        led = my_sig\n    }\n}\n";
    let mut workspace = Workspace::new();
    let top_id = workspace
        .upsert_file("alchitry_top.luc", top_text, FileRole::Source)
        .unwrap();
    let hover_offset = top_text.find("my_sig =").unwrap() + 1;
    let workspace_hover = workspace
        .hover(top_id, TextSize::from(hover_offset as u32))
        .expect("hover on signal");
    let lsp_hover = format_hover(top_text, workspace_hover);
    match lsp_hover.contents {
        HoverContents::Markup(markup) => {
            assert_eq!(markup.kind, MarkupKind::Markdown);
            assert_eq!(markup.value, "```lucid\nsig my_sig[8]\n```");
        }
        other => panic!("expected markdown hover, got {other:?}"),
    }
    assert!(
        highlight_code_block("lucid", "sig my_sig[8]")
            .iter()
            .any(|(_, style)| style.color.is_some())
    );
}

#[test]
fn definition_resolves_enum_variant_in_same_file() {
    use alchitry_project::{FileRole, Workspace};
    use text_size::TextSize;

    let top_text = "module alchitry_top (input clk, output led[8]) {\n    enum State { IDLE, RUN }\n    sig my_sig[8]\n    always {\n        my_sig = State.RUN\n        led = my_sig\n    }\n}\n";
    let mut workspace = Workspace::new();
    let top_id = workspace
        .upsert_file("alchitry_top.luc", top_text, FileRole::Source)
        .unwrap();
    let enum_offset = top_text.find("RUN\n").unwrap() + 1;
    let enum_def = workspace
        .definition(top_id, TextSize::from(enum_offset as u32))
        .expect("enum variant definition");
    assert_eq!(enum_def.file, top_id);
    assert_eq!(
        &top_text
            [u32::from(enum_def.range.start()) as usize..u32::from(enum_def.range.end()) as usize],
        "RUN"
    );
}

#[test]
fn definition_resolves_acf_port_but_ignores_physical_pin_names() {
    use alchitry_boards::Board;
    use alchitry_project::{FileRole, Workspace};
    use text_size::TextSize;

    let top_text = "module alchitry_top (input clk, output led[8]) {\n    always {\n        led = 8h00\n    }\n}\n";
    let acf_text = "pin clk C11;\n";
    let mut workspace = Workspace::new();
    workspace.set_board(Some(Board::AuV2T35));
    workspace.set_top(Some("alchitry_top".to_owned()));
    let top_id = workspace
        .upsert_file("source/alchitry_top.luc", top_text, FileRole::Source)
        .unwrap();
    let acf_id = workspace
        .upsert_file("constraint/pins.acf", acf_text, FileRole::Source)
        .unwrap();

    let acf_port_offset = acf_text.find("clk").unwrap() + 1;
    let acf_port_def = workspace
        .definition(acf_id, TextSize::from(acf_port_offset as u32))
        .expect("ACF port should resolve to top module port");
    assert_eq!(acf_port_def.file, top_id);

    let acf_pin_offset = acf_text.find("C11").unwrap() + 1;
    assert!(
        workspace
            .definition(acf_id, TextSize::from(acf_pin_offset as u32))
            .is_none(),
        "ACF pin name must not be ctrl+clickable"
    );
}

#[test]
fn native_constraint_bracket_matching_and_tcl_folding_handle_comments_and_blocks() {
    let xdc = concat!(
        "# [ignored comment bracket\n",
        "foreach p [get_ports {led[*]}] {\n",
        "    set_property IOSTANDARD LVCMOS33 $p\n",
        "}\n",
    );
    let open_bracket = xdc.find("[get_ports").unwrap();
    let close_bracket = xdc.find("}] {").unwrap() + 1;
    assert_eq!(
        matching_bracket_pair("xdc", xdc, open_bracket),
        Some((
            open_bracket..open_bracket + 1,
            close_bracket..close_bracket + 1
        ))
    );
    let comment_bracket = xdc.find('[').unwrap();
    assert_eq!(matching_bracket_pair("xdc", xdc, comment_bracket), None);

    let folds = tcl_fold_ranges(xdc);
    assert_eq!(folds, vec![FoldRange::new(1, 3)]);
}

#[test]
fn completion_item_with_edit_replaces_dollar_and_backtick_prefixes() {
    use alchitry_project::{CompletionKind, WorkspaceCompletion};
    use lsp_types::CompletionTextEdit;

    let sv_dollar = "assign w = $cl;";
    let item = completion_item_with_edit(
        &WorkspaceCompletion {
            label: "$clog2".to_owned(),
            kind: CompletionKind::Signal,
            detail: None,
            insert_text: None,
        },
        sv_dollar,
        sv_dollar.find(';').unwrap(),
    )
    .expect("completion item");
    let Some(CompletionTextEdit::Edit(edit)) = item.text_edit else {
        panic!("expected TextEdit");
    };
    assert_eq!(edit.range.start.character, 11);
    assert_eq!(edit.range.end.character, 14);
    assert_eq!(edit.new_text, "$clog2");

    let sv_multi_dollar = "if ($value$p)";
    let item = completion_item_with_edit(
        &WorkspaceCompletion {
            label: "$value$plusargs".to_owned(),
            kind: CompletionKind::Signal,
            detail: None,
            insert_text: None,
        },
        sv_multi_dollar,
        sv_multi_dollar.find(')').unwrap(),
    )
    .expect("completion item");
    let Some(CompletionTextEdit::Edit(edit)) = item.text_edit else {
        panic!("expected TextEdit");
    };
    assert_eq!(edit.range.start.character, 4);
    assert_eq!(edit.range.end.character, 12);
    assert_eq!(edit.new_text, "$value$plusargs");

    let sv_macro = "localparam X = `MY;";
    let item = completion_item_with_edit(
        &WorkspaceCompletion {
            label: "`MY_CONST".to_owned(),
            kind: CompletionKind::Constant,
            detail: None,
            insert_text: None,
        },
        sv_macro,
        sv_macro.find(';').unwrap(),
    )
    .expect("completion item");
    let Some(CompletionTextEdit::Edit(edit)) = item.text_edit else {
        panic!("expected TextEdit");
    };
    assert_eq!(edit.range.start.character, 15);
    assert_eq!(edit.range.end.character, 18);
    assert_eq!(edit.new_text, "`MY_CONST");
}
