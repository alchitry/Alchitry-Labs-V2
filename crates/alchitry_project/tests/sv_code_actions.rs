use alchitry_diagnostics::FileId;
use alchitry_project::{CodeActionKind, FileRole, Workspace, WorkspaceCodeAction};
use text_size::{TextRange, TextSize};

fn apply_edits(text: &str, file: FileId, edits: &[(FileId, TextRange, String)]) -> String {
    let mut matching: Vec<(usize, usize, &str)> = edits
        .iter()
        .filter(|(f, _, _)| *f == file)
        .map(|(_, range, repl)| {
            (
                u32::from(range.start()) as usize,
                u32::from(range.end()) as usize,
                repl.as_str(),
            )
        })
        .collect();
    matching.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut out = text.to_owned();
    for (start, end, repl) in matching {
        out.replace_range(start..end, repl);
    }
    out
}

fn find_action<'a>(
    actions: &'a [WorkspaceCodeAction],
    needle: &str,
) -> Option<&'a WorkspaceCodeAction> {
    actions.iter().find(|a| a.title.contains(needle))
}

fn range_of(text: &str, needle: &str) -> TextRange {
    let start = text
        .find(needle)
        .unwrap_or_else(|| panic!("needle `{needle}` not found in:\n{text}"));
    TextRange::new(
        TextSize::from(start as u32),
        TextSize::from((start + needle.len()) as u32),
    )
}

#[test]
fn sv_exposes_astli_lint_autofixes_and_suppression() {
    let src = concat!(
        "module top (\n",
        "    input logic clk,\n",
        "    input logic a,\n",
        "    output logic q,\n",
        "    output logic y,\n",
        "    output logic z\n",
        ");\n",
        "    always_ff @(posedge clk) begin\n",
        "        q = a;\n",
        "    end\n",
        "    always @(*) begin\n",
        "        y = a;\n",
        "    end\n",
        "    always_comb begin\n",
        "        z <= a;\n",
        "    end\n",
        "endmodule\n",
    );
    let mut ws = Workspace::new();
    let file = ws.upsert_file("top.sv", src, FileRole::Source).unwrap();

    // 1. `always-ff-non-blocking` quick fix (`=` -> `<=`) + indented `(* astli_allow *)` suppression.
    let ff_actions = ws.code_actions(file, range_of(src, "q = a;"));
    let non_blocking_fix = ff_actions
        .iter()
        .find(|a| a.diagnostic_code.as_deref() == Some("always-ff-non-blocking") && a.is_preferred)
        .unwrap_or_else(|| panic!("expected always-ff-non-blocking fix, got: {ff_actions:#?}"));
    let fixed_ff = apply_edits(src, file, &non_blocking_fix.edits);
    assert!(
        fixed_ff.contains("q <= a;"),
        "expected non-blocking fix, got:\n{fixed_ff}"
    );

    let suppress = find_action(&ff_actions, "(* astli_allow *)")
        .unwrap_or_else(|| panic!("expected astli_allow suppression, got: {ff_actions:#?}"));
    let suppressed = apply_edits(src, file, &suppress.edits);
    assert!(
        suppressed.contains("    (* astli_allow = \"always-ff-non-blocking\" *)\n    always_ff"),
        "expected indented astli_allow attribute above always_ff, got:\n{suppressed}"
    );

    // 2. `always-comb` quick fix (`always @(*)` -> `always_comb`).
    let comb_actions = ws.code_actions(file, range_of(src, "always @(*)"));
    let comb_fix = comb_actions
        .iter()
        .find(|a| a.diagnostic_code.as_deref() == Some("always-comb") && a.is_preferred)
        .unwrap_or_else(|| panic!("expected always-comb fix, got: {comb_actions:#?}"));
    let fixed_comb = apply_edits(src, file, &comb_fix.edits);
    assert!(
        fixed_comb.contains("always_comb begin"),
        "expected always_comb replacement, got:\n{fixed_comb}"
    );

    // 3. `always-comb-blocking` quick fix (`<=` -> `=`).
    let blocking_actions = ws.code_actions(file, range_of(src, "z <= a;"));
    let blocking_fix = blocking_actions
        .iter()
        .find(|a| a.diagnostic_code.as_deref() == Some("always-comb-blocking") && a.is_preferred)
        .unwrap_or_else(|| panic!("expected always-comb-blocking fix, got: {blocking_actions:#?}"));
    let fixed_blocking = apply_edits(src, file, &blocking_fix.edits);
    assert!(
        fixed_blocking.contains("z = a;"),
        "expected blocking assignment fix, got:\n{fixed_blocking}"
    );
}

#[test]
fn sv_connects_missing_ports_for_sv_and_lucid_modules() {
    let sub_sv = concat!(
        "module sv_child (\n",
        "    input logic clk,\n",
        "    input logic en,\n",
        "    output logic done\n",
        ");\n",
        "    assign done = clk & en;\n",
        "endmodule\n",
    );
    let sub_luc = "module lucid_child (input clk, input din, output dout) {\n    always {\n        dout = clk & din\n    }\n}\n";
    let top = concat!(
        "module top (input logic clk);\n",
        "    sv_child u_sv (\n",
        "        .clk(clk)\n",
        "    );\n",
        "    lucid_child u_luc (.clk(clk));\n",
        "endmodule\n",
    );
    let mut ws = Workspace::new();
    ws.upsert_file("sv_child.sv", sub_sv, FileRole::Source)
        .unwrap();
    ws.upsert_file("lucid_child.luc", sub_luc, FileRole::Source)
        .unwrap();
    let top_file = ws.upsert_file("top.sv", top, FileRole::Source).unwrap();

    // Multi-line SV instance missing 2 ports (`en`, `done`).
    let sv_actions = ws.code_actions(top_file, range_of(top, "u_sv"));
    let connect_all = find_action(&sv_actions, "Connect all 2 missing ports")
        .unwrap_or_else(|| panic!("expected Connect all missing ports, got: {sv_actions:#?}"));
    let patched_sv = apply_edits(top, top_file, &connect_all.edits);
    assert!(
        patched_sv.contains(".en()") && patched_sv.contains(".done()"),
        "expected .en() and .done() inserted:\n{patched_sv}"
    );

    // Single-line Lucid instance missing 2 ports (`din`, `dout`).
    let luc_actions = ws.code_actions(top_file, range_of(top, "u_luc"));
    let connect_luc =
        find_action(&luc_actions, "Connect all 2 missing ports").unwrap_or_else(|| {
            panic!("expected Connect all missing ports for Lucid, got: {luc_actions:#?}")
        });
    let patched_luc = apply_edits(top, top_file, &connect_luc.edits);
    assert!(
        patched_luc.contains(".din()") && patched_luc.contains(".dout()"),
        "expected .din() and .dout() inserted:\n{patched_luc}"
    );
}

#[test]
fn sv_typo_fixes_declare_signal_case_default_and_remove_unused() {
    let pkg = "package helper_pkg;\n    localparam int ONE = 1;\nendpackage\n";
    let child = concat!(
        "module worker #(parameter int WIDTH = 8) (\n",
        "    input logic clk,\n",
        "    output logic valid\n",
        ");\n",
        "    assign valid = clk;\n",
        "endmodule\n",
    );
    let top = concat!(
        "module top (\n",
        "    input logic clk,\n",
        "    input logic [1:0] sel,\n",
        "    output logic out_bit\n",
        ");\n",
        "    import helper_pkg::*;\n",
        "    localparam int DEAD_P = 4;\n",
        "    logic keep_sig, dead_sig;\n",
        "    assign keep_sig = clk;\n",
        "    workr #(.WIDT(4)) u_bad (.clck(clk), .valid(out_bit));\n",
        "    assign out_bit = missing_sig & keep_sig;\n",
        "    logic mux_out;\n",
        "    always_comb begin\n",
        "        case (sel)\n",
        "            2'd0: mux_out = keep_sig;\n",
        "            2'd1: mux_out = clk;\n",
        "        endcase\n",
        "    end\n",
        "endmodule\n",
    );
    let mut ws = Workspace::new();
    ws.upsert_file("helper_pkg.sv", pkg, FileRole::Source)
        .unwrap();
    ws.upsert_file("worker.sv", child, FileRole::Source)
        .unwrap();
    let top_file = ws.upsert_file("top.sv", top, FileRole::Source).unwrap();

    // 1. Typo fix for `unknown-definition` (`workr` -> `worker`).
    let def_actions = ws.code_actions(top_file, range_of(top, "workr"));
    let def_fix = find_action(&def_actions, "Replace with `worker`")
        .unwrap_or_else(|| panic!("expected module typo fix, got: {def_actions:#?}"));
    assert!(apply_edits(top, top_file, &def_fix.edits).contains("worker #(.WIDT(4))"));

    // 2. Declare missing signal (`missing_sig`) quick fix.
    let undecl_actions = ws.code_actions(top_file, range_of(top, "missing_sig"));
    let decl_fix = find_action(&undecl_actions, "Declare `logic missing_sig;`")
        .unwrap_or_else(|| panic!("expected declare signal fix, got: {undecl_actions:#?}"));
    assert_eq!(decl_fix.kind, CodeActionKind::QuickFix);
    let declared = apply_edits(top, top_file, &decl_fix.edits);
    assert!(
        declared.contains("logic missing_sig;\n"),
        "expected logic declaration:\n{declared}"
    );

    // 3. Add `default: ;` branch for incomplete case / inferred latch.
    let case_actions = ws.code_actions(top_file, range_of(top, "case (sel)"));
    let default_fix = find_action(&case_actions, "Add `default: ;` branch")
        .unwrap_or_else(|| panic!("expected add default branch fix, got: {case_actions:#?}"));
    let with_default = apply_edits(top, top_file, &default_fix.edits);
    assert!(
        with_default.contains("default: ;\n        endcase"),
        "expected default branch before endcase:\n{with_default}"
    );

    // 4. Remove unused signal from multi-declarator (`logic keep_sig, dead_sig;` -> `logic keep_sig;`).
    let dead_actions = ws.code_actions(top_file, range_of(top, "dead_sig"));
    let remove_sig = find_action(&dead_actions, "Remove unused signal `dead_sig`")
        .unwrap_or_else(|| panic!("expected remove unused signal fix, got: {dead_actions:#?}"));
    let removed_sig = apply_edits(top, top_file, &remove_sig.edits);
    assert!(
        removed_sig.contains("logic keep_sig;"),
        "expected keep_sig preserved after removing dead_sig:\n{removed_sig}"
    );
    assert!(
        !removed_sig.contains("dead_sig"),
        "expected dead_sig removed:\n{removed_sig}"
    );

    // 5. Remove unused parameter (`DEAD_P`).
    let param_actions = ws.code_actions(top_file, range_of(top, "DEAD_P"));
    let remove_param = find_action(&param_actions, "Remove unused parameter `DEAD_P`")
        .unwrap_or_else(|| panic!("expected remove unused param fix, got: {param_actions:#?}"));
    assert!(
        !apply_edits(top, top_file, &remove_param.edits).contains("DEAD_P"),
        "expected DEAD_P removed"
    );

    // 6. Remove unused import (`import helper_pkg::*;`).
    let import_actions = ws.code_actions(top_file, range_of(top, "import helper_pkg::*;"));
    let remove_import = find_action(&import_actions, "Remove unused import")
        .unwrap_or_else(|| panic!("expected remove unused import fix, got: {import_actions:#?}"));
    assert!(
        !apply_edits(top, top_file, &remove_import.edits).contains("import helper_pkg::*;"),
        "expected unused import removed"
    );
}

#[test]
fn sv_code_actions_handle_utf8_comments_single_line_constructs_and_genvar() {
    let child = concat!(
        "module sv_child (\n",
        "    input logic clk,\n",
        "    input logic en,\n",
        "    output logic done\n",
        ");\n",
        "    assign done = clk & en;\n",
        "endmodule\n",
    );
    let top = concat!(
        "module top (input logic clk);\n",
        "    genvar dead_g;\n",
        "    sv_child u_utf8 (\n",
        "        .clk(clk) // café\n",
        "    );\n",
        "    sv_child u_same_line (\n",
        "        .clk(clk));\n",
        "    sv_child u_blk_cmt (\n",
        "        .clk(clk) /* multi\n",
        "     */ );\n",
        "    sv_child u_inline_cmt (.clk(clk) /* café */);\n",
        "endmodule\n",
        "module oneline(input logic a, output logic b); assign b = undecl_x; endmodule\n",
        "module case_oneline(input logic [1:0] sel, output logic y);\n",
        "    always_comb begin\n",
        "        case (sel) 2'd0: y = 1'b1; endcase\n",
        "    end\n",
        "endmodule\n",
    );

    let mut ws = Workspace::new();
    ws.upsert_file("sv_child.sv", child, FileRole::Source)
        .unwrap();
    let top_file = ws.upsert_file("top.sv", top, FileRole::Source).unwrap();

    // 1. Multiline port insertion with non-ASCII trailing comment preserves the comment and stays valid SV.
    let utf8_actions = ws.code_actions(top_file, range_of(top, "u_utf8"));
    let utf8_fix = find_action(&utf8_actions, "Connect all 2 missing ports")
        .unwrap_or_else(|| panic!("expected port fix on u_utf8, got: {utf8_actions:#?}"));
    let patched_utf8 = apply_edits(top, top_file, &utf8_fix.edits);
    assert!(
        patched_utf8.contains(".clk(clk), // café\n      .en(),\n      .done()\n    );"),
        "expected comma before // café and preserved comment:\n{patched_utf8}"
    );

    // 2. Multiline port list whose `)` shares a line with `.clk(clk)` moves `)` cleanly onto an indented line.
    let same_line_actions = ws.code_actions(top_file, range_of(top, "u_same_line"));
    let same_line_fix = find_action(&same_line_actions, "Connect all 2 missing ports")
        .unwrap_or_else(|| panic!("expected port fix on u_same_line, got: {same_line_actions:#?}"));
    let patched_same_line = apply_edits(top, top_file, &same_line_fix.edits);
    assert!(
        patched_same_line.contains(".clk(clk),\n      .en(),\n      .done()\n    );"),
        "expected indented closing paren:\n{patched_same_line}"
    );

    // 2b. Multiline port list ending in a multi-line block comment closing on the `)` line
    //     does NOT insert ports inside the block comment.
    let blk_actions = ws.code_actions(top_file, range_of(top, "u_blk_cmt"));
    let blk_fix = find_action(&blk_actions, "Connect all 2 missing ports")
        .unwrap_or_else(|| panic!("expected port fix on u_blk_cmt, got: {blk_actions:#?}"));
    let patched_blk = apply_edits(top, top_file, &blk_fix.edits);
    assert!(
        patched_blk.contains(".clk(clk), /* multi\n     */\n      .en(),\n      .done()\n    );"),
        "expected ports inserted after closing */ outside block comment:\n{patched_blk}"
    );

    // 3. Single-line port list with trailing block comment containing UTF-8 inserts before the comment.
    let inline_actions = ws.code_actions(top_file, range_of(top, "u_inline_cmt"));
    let inline_fix = find_action(&inline_actions, "Connect all 2 missing ports")
        .unwrap_or_else(|| panic!("expected port fix on u_inline_cmt, got: {inline_actions:#?}"));
    let patched_inline = apply_edits(top, top_file, &inline_fix.edits);
    assert!(
        patched_inline.contains("u_inline_cmt (.clk(clk), .en(), .done() /* café */);"),
        "expected ports inserted before /* café */:\n{patched_inline}"
    );

    // 4. Single-line module `Declare logic undecl_x;` inserts inline inside the module before `assign`.
    let oneline_actions = ws.code_actions(top_file, range_of(top, "undecl_x"));
    let oneline_fix =
        find_action(&oneline_actions, "Declare `logic undecl_x;`").unwrap_or_else(|| {
            panic!("expected declare fix in single-line module, got: {oneline_actions:#?}")
        });
    let patched_oneline = apply_edits(top, top_file, &oneline_fix.edits);
    assert!(
        patched_oneline.contains(
            "module oneline(input logic a, output logic b); logic undecl_x; assign b = undecl_x; endmodule"
        ),
        "expected inline declaration inside single-line module:\n{patched_oneline}"
    );

    // 5. Single-line `case` statement inserts `default: ;` inline right before `endcase`.
    let case_actions = ws.code_actions(top_file, range_of(top, "case (sel)"));
    let case_fix = find_action(&case_actions, "Add `default: ;` branch").unwrap_or_else(|| {
        panic!("expected default branch fix on single-line case, got: {case_actions:#?}")
    });
    let patched_case = apply_edits(top, top_file, &case_fix.edits);
    assert!(
        patched_case.contains("case (sel) 2'd0: y = 1'b1; default: ; endcase"),
        "expected inline default branch before endcase:\n{patched_case}"
    );

    // 6. Unused genvar gets a `Remove unused genvar` quick fix.
    let genvar_actions = ws.code_actions(top_file, range_of(top, "dead_g"));
    let genvar_fix = find_action(&genvar_actions, "Remove unused genvar `dead_g`")
        .unwrap_or_else(|| panic!("expected unused genvar removal, got: {genvar_actions:#?}"));
    let patched_genvar = apply_edits(top, top_file, &genvar_fix.edits);
    assert!(
        !patched_genvar.contains("dead_g"),
        "expected dead_g removed:\n{patched_genvar}"
    );
}

#[test]
fn sv_astli_allow_inserts_inline_for_else_if_and_single_line_constructs() {
    // 1. `end else if (b)` must insert inline before `if`, NEVER before `end`.
    let else_if_src = concat!(
        "module top (\n",
        "    input logic clk, input logic a, input logic b,\n",
        "    output logic r, output logic q\n",
        ");\n",
        "    always_ff @(posedge clk) begin\n",
        "        if (a) begin\n",
        "            r <= 1'b0;\n",
        "        end else if (b) begin\n",
        "            q = 1'b1;\n",
        "        end\n",
        "    end\n",
        "endmodule\n",
    );
    let mut ws = Workspace::new();
    let file = ws
        .upsert_file("top.sv", else_if_src, FileRole::Source)
        .unwrap();

    let else_if_actions = ws.code_actions(file, range_of(else_if_src, "q = 1'b1;"));
    let suppress_else_if = find_action(&else_if_actions, "Suppress `always-ff-non-blocking`")
        .unwrap_or_else(|| panic!("expected astli_allow on else-if, got: {else_if_actions:#?}"));
    let patched_else_if = apply_edits(else_if_src, file, &suppress_else_if.edits);
    assert!(
        patched_else_if
            .contains("end else (* astli_allow = \"always-ff-non-blocking\" *) if (b) begin"),
        "expected inline astli_allow after `else` and before `if`, got:\n{patched_else_if}"
    );
    ws.upsert_file("top.sv", &patched_else_if, FileRole::Source)
        .unwrap();
    let diags_after = ws.diagnostics();
    assert!(
        !diags_after.iter().any(|d| {
            d.code == "always-ff-non-blocking"
                || d.severity == alchitry_diagnostics::Severity::Error
        }),
        "patched else-if should waive warning without errors, got: {diags_after:#?}"
    );

    // 2. Single-line `logic unused_inline; always_comb if (a) y <= b;`:
    //    attaching to `if` must insert inline before `if`, not before `logic unused_inline;`.
    let single_line_src = concat!(
        "module top (\n",
        "    input logic a, input logic b,\n",
        "    output logic y\n",
        ");\n",
        "    logic unused_inline; always_comb if (a) y <= b; else y <= 1'b0;\n",
        "endmodule\n",
    );
    ws.upsert_file("top.sv", single_line_src, FileRole::Source)
        .unwrap();
    let single_line_actions = ws.code_actions(file, range_of(single_line_src, "y <= b;"));
    let suppress_single = find_action(&single_line_actions, "Suppress `always-comb-blocking`")
        .unwrap_or_else(|| {
            panic!("expected astli_allow on single-line if, got: {single_line_actions:#?}")
        });
    let patched_single = apply_edits(single_line_src, file, &suppress_single.edits);
    assert!(
        patched_single.contains(
            "logic unused_inline; always_comb (* astli_allow = \"always-comb-blocking\" *) if (a) y <= b;"
        ),
        "expected inline astli_allow before `if` without attaching to outer item, got:\n{patched_single}"
    );
    ws.upsert_file("top.sv", &patched_single, FileRole::Source)
        .unwrap();
    let diags_single = ws.diagnostics();
    assert!(
        !diags_single.iter().any(|d| {
            d.code == "always-comb-blocking" || d.severity == alchitry_diagnostics::Severity::Error
        }),
        "patched single-line if should waive warning without errors, got: {diags_single:#?}"
    );
}
