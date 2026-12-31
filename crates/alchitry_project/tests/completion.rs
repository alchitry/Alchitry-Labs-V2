use alchitry_diagnostics::FileId;
use alchitry_project::{CompletionKind, FileRole, Workspace};
use text_size::TextSize;

fn add_lucid(workspace: &mut Workspace, path: &str, text: &str) -> FileId {
    workspace.upsert_file(path, text, FileRole::Source).unwrap()
}

fn cursor(text: &str, marker: &str, after: usize) -> TextSize {
    TextSize::from((text.find(marker).unwrap() + after) as u32)
}

fn completions_at(
    workspace: &mut Workspace,
    file: FileId,
    offset: TextSize,
) -> Vec<(String, CompletionKind)> {
    workspace
        .completions(file, offset)
        .into_iter()
        .map(|completion| (completion.label, completion.kind))
        .collect()
}

fn has(completions: &[(String, CompletionKind)], label: &str) -> bool {
    completions.iter().any(|(candidate, _)| candidate == label)
}

fn contains_kind(
    completions: &[(String, CompletionKind)],
    label: &str,
    kind: CompletionKind,
) -> bool {
    completions
        .iter()
        .any(|(candidate, candidate_kind)| candidate == label && *candidate_kind == kind)
}

const FIXTURE: &str = "global w_globals {\n    const w_global_const = 1\n    enum WGlobalEnum { W_GLOBAL_ONE, W_GLOBAL_TWO }\n}\nmodule child #(w_child_param = 1, w_child_param2 = w_child_param) (input w_child_input, output w_child_output) {}\nmodule top #(w_param = 1) (input w_input, output w_output) {\n    const w_const = w_param\n    enum WLocalEnum { W_LOCAL_ONE, W_LOCAL_TWO }\n    struct Packet { w_field, w_other_field }\n    sig w_local\n    sig w_data <Packet>\n    dff w_ff\n    child w_inst (.w_child_output(w), #w_child_param(w))\n    always {\n        w = 0\n        i = 0\n        w_output = w\n        w_output = w_inst.w_child_output\n        w_inst.w_child_input = 0\n        w_ff.d = 0\n        w_output = w_ff.q\n        w_output = WLocalEnum.W_LOCAL_ONE\n        w_output = w_globals.w_global_const\n        w_output = w_globals.WGlobalEnum.W_GLOBAL_ONE\n        w_data.w_field = 0\n        w_output = w_data.w_other_field\n    }\n}\n";

#[test]
fn write_and_read_contexts_filter_by_signal_direction_and_kind() {
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "completion.luc", FIXTURE);

    let write = completions_at(&mut workspace, file, cursor(FIXTURE, "        w =", 9));
    assert!(has(&write, "w_output"));
    assert!(has(&write, "w_local"));
    assert!(has(&write, "w_ff.d"));
    assert!(has(&write, "w_inst.w_child_input"));
    assert!(!has(&write, "w_ff"));
    assert!(!has(&write, "w_inst"));
    assert!(!has(&write, "w_ff.q"));
    assert!(!has(&write, "w_inst.w_child_output"));
    assert!(!has(&write, "w_input"));
    assert!(!has(&write, "w_const"));
    assert!(!has(&write, "w_param"));

    let statement_keyword = completions_at(&mut workspace, file, cursor(FIXTURE, "        i =", 9));
    assert!(contains_kind(
        &statement_keyword,
        "if",
        CompletionKind::Keyword
    ));

    let read = completions_at(
        &mut workspace,
        file,
        cursor(FIXTURE, "w_output = w\n", "w_output = w".len()),
    );
    assert!(has(&read, "w_input"));
    assert!(has(&read, "w_const"));
    assert!(has(&read, "w_param"));
    assert!(has(&read, "w_inst.w_child_output"));
    assert!(!has(&read, "w_ff.d"));
    assert!(has(&read, "w_ff.q"));
    assert!(!has(&read, "w_inst"));
    assert!(!has(&read, "w_output"));
}

#[test]
fn dotted_instance_and_dff_members_follow_read_and_write_access() {
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "completion.luc", FIXTURE);

    let instance_read = completions_at(
        &mut workspace,
        file,
        cursor(
            FIXTURE,
            "w_output = w_inst.w_child_output",
            "w_output = w_inst.".len(),
        ),
    );
    assert!(has(&instance_read, "w_child_output"));
    assert!(!has(&instance_read, "w_child_input"));

    let instance_write = completions_at(
        &mut workspace,
        file,
        cursor(FIXTURE, "w_inst.w_child_input = 0", "w_inst.".len()),
    );
    assert!(has(&instance_write, "w_child_input"), "{instance_write:?}");
    assert!(!has(&instance_write, "w_child_output"));

    let dff_write = completions_at(
        &mut workspace,
        file,
        cursor(FIXTURE, "w_ff.d = 0", "w_ff.".len()),
    );
    assert!(has(&dff_write, "d"));
    assert!(!has(&dff_write, "q"));

    let dff_read = completions_at(
        &mut workspace,
        file,
        cursor(FIXTURE, "w_output = w_ff.q", "w_output = w_ff.".len()),
    );
    assert!(!has(&dff_read, "d"));
    assert!(has(&dff_read, "q"));
}

#[test]
fn dffs_in_nested_assignment_blocks_are_suggested_with_access_filtering() {
    let text = "module top (input clk, input rst, output led) {\n    .clk(clk) {\n        .rst(rst) {\n            dff ctr[8]\n        }\n        dff top_ff\n    }\n    always {\n        led = ctr\n        led = top\n        led = ctr.\n    }\n}\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "nested_dffs.luc", text);

    let unqualified_read = completions_at(
        &mut workspace,
        file,
        cursor(text, "        led = ctr\n", "        led = ctr".len()),
    );
    assert!(!has(&unqualified_read, "ctr.d"), "{unqualified_read:?}");
    assert!(has(&unqualified_read, "ctr.q"), "{unqualified_read:?}");

    let other_unqualified_read = completions_at(
        &mut workspace,
        file,
        cursor(text, "        led = top\n", "        led = top".len()),
    );
    assert!(
        has(&other_unqualified_read, "top_ff.q"),
        "{other_unqualified_read:?}"
    );

    let qualified_read = completions_at(
        &mut workspace,
        file,
        cursor(text, "        led = ctr.\n", "        led = ctr.".len()),
    );
    assert!(!has(&qualified_read, "d"), "{qualified_read:?}");
    assert!(has(&qualified_read, "q"), "{qualified_read:?}");
}

#[test]
fn connection_values_and_parameter_defaults_are_contextual() {
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "completion.luc", FIXTURE);

    let output_connection = completions_at(
        &mut workspace,
        file,
        cursor(FIXTURE, ".w_child_output(w)", ".w_child_output(w".len()),
    );
    assert!(has(&output_connection, "w_output"));
    assert!(!has(&output_connection, "w_input"));
    assert!(!has(&output_connection, "w_const"));

    let parameter_connection = completions_at(
        &mut workspace,
        file,
        cursor(FIXTURE, "#w_child_param(w)", "#w_child_param(w".len()),
    );
    assert!(has(&parameter_connection, "w_const"));
    assert!(has(&parameter_connection, "w_param"));
    assert!(!has(&parameter_connection, "w_local"));

    let parameter_default = completions_at(
        &mut workspace,
        file,
        cursor(
            FIXTURE,
            "w_child_param2 = w_child_param",
            "w_child_param2 = w".len(),
        ),
    );
    assert!(has(&parameter_default, "w_child_param"));
}

#[test]
fn enum_and_global_namespace_members_are_contextual() {
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "completion.luc", FIXTURE);

    let local_enum = completions_at(
        &mut workspace,
        file,
        cursor(
            FIXTURE,
            "w_output = WLocalEnum.W_LOCAL_ONE",
            "w_output = WLocalEnum.".len(),
        ),
    );
    assert!(has(&local_enum, "W_LOCAL_ONE"));

    let global_namespace = completions_at(
        &mut workspace,
        file,
        cursor(
            FIXTURE,
            "w_output = w_globals.w_global_const",
            "w_output = w_globals.".len(),
        ),
    );
    assert!(has(&global_namespace, "w_global_const"));
    assert!(!has(&global_namespace, "WGlobalEnum"));
    assert!(has(&global_namespace, "WGlobalEnum.W_GLOBAL_ONE"));

    let global_enum = completions_at(
        &mut workspace,
        file,
        cursor(
            FIXTURE,
            "w_globals.WGlobalEnum.W_GLOBAL_ONE",
            "w_globals.WGlobalEnum.".len(),
        ),
    );
    assert!(has(&global_enum, "W_GLOBAL_ONE"));
}

#[test]
fn enum_values_are_unqualified_candidates_except_in_width_calls() {
    let text = "global w_globals {\n    enum WGlobalEnum { W_GLOBAL_ONE, W_GLOBAL_TWO }\n}\nmodule top (input w_input, output w_output) {\n    enum WLocalEnum { W_LOCAL_ONE, W_LOCAL_TWO }\n    const w_enum_const = WL\n    always {\n        w_output = WL\n        w_output = $width(WL\n    }\n}\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "enum-completion.luc", text);

    let read = completions_at(
        &mut workspace,
        file,
        cursor(text, "w_output = WL", "w_output = WL".len()),
    );
    assert!(has(&read, "WLocalEnum.W_LOCAL_ONE"), "{read:?}");
    assert!(!has(&read, "WLocalEnum"), "{read:?}");

    let constant = completions_at(
        &mut workspace,
        file,
        cursor(
            text,
            "const w_enum_const = WL",
            "const w_enum_const = WL".len(),
        ),
    );
    assert!(has(&constant, "WLocalEnum.W_LOCAL_ONE"), "{constant:?}");
    assert!(!has(&constant, "WLocalEnum"), "{constant:?}");

    let width = completions_at(
        &mut workspace,
        file,
        cursor(text, "w_output = $width(WL", "w_output = $width(WL".len()),
    );
    assert!(has(&width, "WLocalEnum"), "{width:?}");
    assert!(!has(&width, "WLocalEnum.W_LOCAL_ONE"), "{width:?}");
}

#[test]
fn connection_names_filter_ports_and_parameters() {
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "completion.luc", FIXTURE);

    let port_names = completions_at(
        &mut workspace,
        file,
        cursor(FIXTURE, ".w_child_output(w)", 1),
    );
    assert!(has(&port_names, "w_child_input"), "{port_names:?}");
    assert!(has(&port_names, "w_child_output"));
    assert!(!has(&port_names, "w_child_param"));

    let param_names = completions_at(
        &mut workspace,
        file,
        cursor(FIXTURE, "#w_child_param(w)", 1),
    );
    assert!(has(&param_names, "w_child_param"));
    assert!(!has(&param_names, "w_child_input"));
}

#[test]
fn struct_members_complete_in_read_and_write_contexts() {
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "completion.luc", FIXTURE);

    let struct_write = completions_at(
        &mut workspace,
        file,
        cursor(FIXTURE, "w_data.w_field = 0", "w_data.".len()),
    );
    assert!(has(&struct_write, "w_field"));
    assert!(has(&struct_write, "w_other_field"));

    let struct_read = completions_at(
        &mut workspace,
        file,
        cursor(
            FIXTURE,
            "w_output = w_data.w_other_field",
            "w_output = w_data.".len(),
        ),
    );
    assert!(has(&struct_read, "w_field"));
    assert!(has(&struct_read, "w_other_field"));
}

#[test]
fn partially_typed_identifiers_complete_signals_for_their_context() {
    let header = "module top (input clk, input rst, output led, output io_led) {\n    sig counter\n    const LIMIT = 4\n";
    for (text, marker, expected) in [
        (
            format!("{header}    always {{\n        l\n    }}\n}}\n"),
            "        l",
            "led",
        ),
        (
            format!("{header}    always {{\n        l\n        counter = 0\n    }}\n}}\n"),
            "        l",
            "led",
        ),
        (
            format!("{header}    always {{\n        counter = 0\n        c\n    }}\n}}\n"),
            "        c\n",
            "counter",
        ),
        (
            format!(
                "{header}    always {{\n        if (rst) {{\n            l\n        }}\n    }}\n}}\n"
            ),
            "            l",
            "led",
        ),
    ] {
        let mut workspace = Workspace::new();
        let file = add_lucid(&mut workspace, "typing.luc", &text);
        let completions = completions_at(
            &mut workspace,
            file,
            cursor(&text, marker, marker.trim_end().len()),
        );
        assert!(has(&completions, expected), "{completions:?}\n{text}");
        assert!(!has(&completions, "clk") && !has(&completions, "LIMIT"));
    }

    let text = format!("{header}    always {{\n        led = c\n    }}\n}}\n");
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "typing.luc", &text);
    let completions = completions_at(&mut workspace, file, cursor(&text, "led = c", 7));
    assert!(has(&completions, "clk") && has(&completions, "counter"));
}

#[test]
fn temporary_signals_are_limited_to_their_always_block() {
    let text = "module top () {\n    always {\n        sig tmp_local\n        tmp_ = 0\n    }\n    always {\n        tmp_ = 0\n    }\n}\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "completion.luc", text);

    let first_block = completions_at(&mut workspace, file, cursor(text, "tmp_ = 0", 4));
    assert!(has(&first_block, "tmp_local"));

    let second_position = text.rfind("tmp_ = 0").unwrap() + 4;
    let second_block = completions_at(&mut workspace, file, TextSize::from(second_position as u32));
    assert!(!has(&second_block, "tmp_local"));
}

#[test]
fn module_and_always_statement_starts_offer_only_their_keywords() {
    let text = "module helper () {}\nmodule top () {\n    \n    always {\n        \n    }\n}\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "completion.luc", text);

    let module_body = completions_at(&mut workspace, file, cursor(text, "    \n", 4));
    assert!(contains_kind(
        &module_body,
        "helper",
        CompletionKind::Module
    ));
    assert!(contains_kind(&module_body, "sig", CompletionKind::Keyword));

    let always_body = completions_at(&mut workspace, file, cursor(text, "        \n", 8));
    assert!(contains_kind(&always_body, "if", CompletionKind::Keyword));
    assert!(contains_kind(
        &always_body,
        "repeat",
        CompletionKind::Keyword
    ));
    assert!(!contains_kind(
        &always_body,
        "helper",
        CompletionKind::Module
    ));
}

#[test]
fn fuzzy_lucid_completions_match_subsequences_and_keep_access_filtering() {
    let text = "module top (input clk, output led) {\n    sig counter\n    always {\n        led = cntr\n        led = ld\n    }\n}\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "fuzzy.luc", text);

    let typo_match = completions_at(
        &mut workspace,
        file,
        cursor(text, "led = cntr", "led = cntr".len()),
    );
    assert_eq!(
        typo_match.first().map(|(label, _)| label.as_str()),
        Some("counter")
    );
    assert!(!has(&typo_match, "led"));

    let inaccessible_output = completions_at(
        &mut workspace,
        file,
        cursor(text, "led = ld", "led = ld".len()),
    );
    assert!(!has(&inaccessible_output, "led"), "{inaccessible_output:?}");
}

#[test]
fn generic_completions_accept_fuzzy_subsequences() {
    let text =
        "module top(input clk, output led); logic counter; initial begin cntr = 0; end endmodule\n";
    let mut workspace = Workspace::new();
    let file = workspace
        .upsert_file("fuzzy.sv", text, FileRole::Source)
        .unwrap();

    let completions = workspace.completions(
        file,
        TextSize::from((text.find("cntr").unwrap() + "cntr".len()) as u32),
    );
    assert!(
        completions
            .iter()
            .any(|completion| completion.label == "counter"),
        "{completions:?}"
    );
}

#[test]
fn systemverilog_and_header_complete_keywords_ports_and_params_and_ignore_empty_prefix() {
    let sv = "module top #(parameter BUS_W = 8) (input logic clk_in, output logic out_sig);\n    always_ff @(posedge clk_in) begin end\n    \nendmodule\n";
    let svh = "always_c\n";
    let mut workspace = Workspace::new();
    let sv_file = workspace
        .upsert_file("top.sv", sv, FileRole::Source)
        .unwrap();
    let svh_file = workspace
        .upsert_file("defs.svh", svh, FileRole::Extern)
        .unwrap();

    // Keyword completion in .sv and .svh
    let kw_sv = completions_at(&mut workspace, sv_file, cursor(sv, "always_ff", 7));
    assert!(contains_kind(&kw_sv, "always_ff", CompletionKind::Keyword));
    assert!(contains_kind(
        &kw_sv,
        "always_comb",
        CompletionKind::Keyword
    ));

    let kw_svh = completions_at(&mut workspace, svh_file, TextSize::from(8));
    assert!(contains_kind(
        &kw_svh,
        "always_comb",
        CompletionKind::Keyword
    ));

    // Port & parameter completions in .sv
    let port_comp = completions_at(&mut workspace, sv_file, cursor(sv, "posedge clk_in", 11));
    assert!(contains_kind(&port_comp, "clk_in", CompletionKind::Port));
    let param_comp = completions_at(&mut workspace, sv_file, cursor(sv, "BUS_W", 3));
    assert!(contains_kind(&param_comp, "BUS_W", CompletionKind::Param));

    // Empty prefix (whitespace-only line) returns empty completions.
    let empty = completions_at(&mut workspace, sv_file, cursor(sv, "    \nendmodule", 4));
    assert!(empty.is_empty(), "{empty:?}");
}

#[test]
fn non_completable_languages_offer_no_keywords() {
    let mut workspace = Workspace::new();
    let acf = workspace
        .upsert_file("pins.acf", "always", FileRole::Source)
        .unwrap();
    let alp = workspace
        .upsert_file("proj.alp", "module", FileRole::Source)
        .unwrap();
    let xci = workspace
        .upsert_file("ip/core.xci", "module", FileRole::IpCore)
        .unwrap();

    assert!(workspace.completions(acf, TextSize::from(6)).is_empty());
    assert!(workspace.completions(alp, TextSize::from(6)).is_empty());
    assert!(workspace.completions(xci, TextSize::from(6)).is_empty());
}

#[test]
fn lucid_body_completes_unreferenced_fpga_primitives_without_polluting_expressions() {
    let text = "module top (input clk, output led) {\n    OBUF\n    always {\n        led = OBUF\n    }\n}\n";
    let mut workspace = Workspace::new();
    workspace.set_board(Some(alchitry_boards::Board::Au));
    let file = workspace
        .upsert_file("top.luc", text, FileRole::Source)
        .unwrap();

    let body_completions = completions_at(&mut workspace, file, cursor(text, "    OBUF", 8));
    assert!(
        contains_kind(&body_completions, "OBUFDS", CompletionKind::Module),
        "expected unreferenced OBUFDS primitive in Lucid module body completions, got: {body_completions:?}"
    );

    let expr_completions = completions_at(&mut workspace, file, cursor(text, "led = OBUF", 10));
    assert!(
        !has(&expr_completions, "OBUFDS"),
        "primitive modules must not pollute always-block expression completions: {expr_completions:?}"
    );
}

#[test]
fn sv_completion_scopes_locals_triggers_empty_prefix_and_filters_primitives() {
    let mut workspace = Workspace::new();
    workspace.set_board(Some(alchitry_boards::Board::Au));
    workspace.set_sv_defines(vec![("BOARD_MHZ".to_owned(), "100".to_owned())]);

    let lucid_global = "global Shared {\n    const WIDTH = 8\n}\nmodule lucid_sub #(DIV = 4) (input clk, input din[8], output dout[8]) {\n    sig secret_lucid_local[8]\n    always {\n        secret_lucid_local = din\n        dout = secret_lucid_local\n    }\n}\n";
    workspace
        .upsert_file("lucid_sub.luc", lucid_global, FileRole::Source)
        .unwrap();

    let header = "`define HDR_MAGIC 8'hA5\n";
    workspace
        .upsert_file("defs.svh", header, FileRole::Source)
        .unwrap();

    let sv_pkg = concat!(
        "package my_pkg;\n",
        "    typedef struct packed {\n",
        "        logic valid;\n",
        "        logic [7:0] payload;\n",
        "    } pkt_t;\n",
        "    localparam int PKG_DEPTH = 16;\n",
        "endpackage\n",
        "interface bus_if;\n",
        "    logic req;\n",
        "    logic ack;\n",
        "    modport master (output req, input ack);\n",
        "endinterface\n",
        "module sv_other (\n",
        "    input logic clk,\n",
        "    input logic [7:0] a,\n",
        "    output logic [7:0] b\n",
        ");\n",
        "    logic secret_sv_local;\n",
        "    assign secret_sv_local = ^a;\n",
        "    assign b = {8{secret_sv_local}};\n",
        "endmodule\n",
    );
    workspace
        .upsert_file("pkg.sv", sv_pkg, FileRole::Source)
        .unwrap();

    let top = concat!(
        "`include \"defs.svh\"\n",
        "module top (\n",
        "    input logic clk,\n",
        "    bus_if.master bus,\n",
        "    output logic [7:0] out_bus\n",
        ");\n",
        "    import my_pkg::*;\n",
        "    (*  *)\n",
        "    logic [7:0] local_data;\n",
        "    pkt_t pkt;\n",
        "    bus_if u_if ();\n",
        "    sv_other u_sv (.clk(clk), .);\n",
        "    lucid_sub #() u_luc (.clk(clk), );\n",
        "    always_comb begin\n",
        "        // secret_\n",
        "        local_data = my_pkg::;\n",
        "        local_data = lucid_globals::;\n",
        "        local_data = pkt.;\n",
        "        bus.req = bus.;\n",
        "        local_data = u_sv.;\n",
        "        local_data = u_luc.;\n",
        "        local_data = u_if.;\n",
        "        local_data = `;\n",
        "        local_data = $;\n",
        "        local_data = secret_;\n",
        "        out_bus = OBUF;\n",
        "    end\n",
        "    OBUF\n",
        "endmodule\n",
    );
    let top_file = workspace
        .upsert_file("top.sv", top, FileRole::Source)
        .unwrap();

    // 1. Local scoping: unrelated SV & Lucid module locals must NEVER leak.
    let scoped = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "local_data = secret_", "local_data = secret_".len()),
    );
    assert!(
        !has(&scoped, "secret_sv_local"),
        "unrelated SV local leaked: {scoped:?}"
    );
    assert!(
        !has(&scoped, "secret_lucid_local"),
        "unrelated Lucid local leaked: {scoped:?}"
    );

    // 2. Comment suppression: no completions inside line comment.
    let in_comment = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "// secret_", "// secret_".len()),
    );
    assert!(
        in_comment.is_empty(),
        "expected no completions in comment, got {in_comment:?}"
    );

    // 3. Attribute completion inside `(* `.
    let attrs = completions_at(&mut workspace, top_file, cursor(top, "(* ", "(* ".len()));
    assert!(
        has(&attrs, "ASYNC_REG"),
        "expected ASYNC_REG in attribute completion: {attrs:?}"
    );
    assert!(
        has(&attrs, "astli_allow"),
        "expected astli_allow in attribute completion: {attrs:?}"
    );

    // 4. Empty-prefix `.` inside SV port connection list filters already-connected `clk`.
    let sv_ports = completions_at(
        &mut workspace,
        top_file,
        cursor(top, ".clk(clk), .)", ".clk(clk), .".len()),
    );
    assert!(
        has(&sv_ports, "a") && has(&sv_ports, "b"),
        "expected remaining SV ports: {sv_ports:?}"
    );
    assert!(
        !has(&sv_ports, "clk"),
        "already-connected port must be filtered: {sv_ports:?}"
    );

    // 5. Empty-prefix `#(` and port list on Lucid module instantiated from SV.
    let lucid_params = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "lucid_sub #(", "lucid_sub #(".len()),
    );
    assert!(
        has(&lucid_params, ".DIV"),
        "expected Lucid param .DIV in #(: {lucid_params:?}"
    );
    let lucid_ports = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "u_luc (.clk(clk), )", "u_luc (.clk(clk), ".len()),
    );
    assert!(
        has(&lucid_ports, ".din") && has(&lucid_ports, ".dout"),
        "expected Lucid ports: {lucid_ports:?}"
    );
    assert!(
        !has(&lucid_ports, ".clk"),
        "already-connected Lucid port must be filtered: {lucid_ports:?}"
    );

    // 6. `<pkg>::` and `lucid_globals::` empty-prefix completion.
    let pkg_items = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "my_pkg::", "my_pkg::".len()),
    );
    assert!(
        has(&pkg_items, "pkt_t") && has(&pkg_items, "PKG_DEPTH"),
        "expected package items: {pkg_items:?}"
    );
    let lg_items = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "lucid_globals::", "lucid_globals::".len()),
    );
    assert!(
        has(&lg_items, "G_Shared_WIDTH"),
        "expected synthetic lucid_globals constant: {lg_items:?}"
    );

    // 7. `<expr>.` for packed struct fields, interface ports, and module/interface instances.
    let struct_fields =
        completions_at(&mut workspace, top_file, cursor(top, "pkt.;", "pkt.".len()));
    assert!(
        has(&struct_fields, "valid") && has(&struct_fields, "payload"),
        "expected struct fields: {struct_fields:?}"
    );
    let iface_members = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "bus.req = bus.;", "bus.req = bus.".len()),
    );
    assert!(
        has(&iface_members, "req") && has(&iface_members, "ack"),
        "expected interface members: {iface_members:?}"
    );
    let sv_inst_members = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "local_data = u_sv.;", "local_data = u_sv.".len()),
    );
    assert!(
        has(&sv_inst_members, "clk") && has(&sv_inst_members, "a") && has(&sv_inst_members, "b"),
        "expected sv_other ports on u_sv.: {sv_inst_members:?}"
    );
    let luc_inst_members = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "local_data = u_luc.;", "local_data = u_luc.".len()),
    );
    assert!(
        has(&luc_inst_members, "clk")
            && has(&luc_inst_members, "din")
            && has(&luc_inst_members, "dout"),
        "expected lucid_sub ports on u_luc.: {luc_inst_members:?}"
    );
    let if_inst_members = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "local_data = u_if.;", "local_data = u_if.".len()),
    );
    assert!(
        has(&if_inst_members, "req")
            && has(&if_inst_members, "ack")
            && has(&if_inst_members, "master"),
        "expected bus_if members & modport on u_if.: {if_inst_members:?}"
    );

    // 8. `` ` `` (directives + header macros + project defines) and `$` (system tasks/functions).
    let macros = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "local_data = `;", "local_data = `".len()),
    );
    assert!(
        has(&macros, "`define"),
        "expected directive `define: {macros:?}"
    );
    assert!(
        has(&macros, "`HDR_MAGIC"),
        "expected header macro `HDR_MAGIC: {macros:?}"
    );
    assert!(
        has(&macros, "`BOARD_MHZ"),
        "expected project define `BOARD_MHZ: {macros:?}"
    );

    let sysfns = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "local_data = $;", "local_data = $".len()),
    );
    assert!(
        has(&sysfns, "$clog2") && has(&sysfns, "$sformatf"),
        "expected SV system functions: {sysfns:?}"
    );

    // 9. FPGA primitives only suggested at module-body instantiation statement start, not in expressions.
    let prim_inst = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "    OBUF\n", "    OBUF".len()),
    );
    assert!(
        contains_kind(&prim_inst, "OBUFDS", CompletionKind::Module),
        "expected OBUFDS at module stmt start: {prim_inst:?}"
    );
    let prim_expr = completions_at(
        &mut workspace,
        top_file,
        cursor(top, "out_bus = OBUF;", "out_bus = OBUF".len()),
    );
    assert!(
        !has(&prim_expr, "OBUFDS"),
        "FPGA primitives must not pollute SV expressions: {prim_expr:?}"
    );
}
