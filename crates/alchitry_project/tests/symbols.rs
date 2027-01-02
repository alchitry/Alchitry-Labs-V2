use alchitry_diagnostics::FileId;
use alchitry_project::{CompletionKind, FileRole, Language, SymbolKey, Workspace};
use text_size::{TextRange, TextSize};

fn add_lucid(workspace: &mut Workspace, path: &str, text: &str) -> FileId {
    workspace.upsert_file(path, text, FileRole::Source).unwrap()
}

fn at(text: &str, needle: &str) -> TextSize {
    TextSize::from(text.find(needle).unwrap() as u32)
}

fn ranges_for(workspace: &mut Workspace, key: &SymbolKey) -> Vec<(FileId, TextRange, bool)> {
    workspace
        .symbol_occurrences()
        .into_iter()
        .filter(|occurrence| &occurrence.key == key)
        .map(|occurrence| (occurrence.file, occurrence.range, occurrence.decl))
        .collect()
}

#[test]
fn local_signal_supports_definition_references_and_rename() {
    let text =
        "module top () {\n    sig count\n    always {\n        count = count + 1\n    }\n}\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "top.luc", text);
    let declaration = text.find("count").unwrap();
    let key = SymbolKey::LucidLocal(
        file,
        TextRange::new(
            TextSize::from(declaration as u32),
            TextSize::from((declaration + "count".len()) as u32),
        ),
    );

    let definition = workspace
        .definition(file, at(text, "count ="))
        .expect("local definition");
    assert_eq!(definition.key, key);
    assert!(definition.decl);
    assert_eq!(workspace.references(file, at(text, "count =")).len(), 3);

    let edits = workspace
        .rename(file, at(text, "count ="), "total")
        .unwrap();
    assert_eq!(edits.len(), 3);
    assert!(edits.iter().all(|edit| edit.2 == "total"));
}

#[test]
fn lucid_completions_include_local_symbols_and_keywords() {
    let text = "module top () {\n    sig ready\n    always { ready = ready + 1 }\n}\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "top.luc", text);

    let symbol_completions = workspace.completions(file, at(text, "ready =") + TextSize::from(3));
    assert!(symbol_completions.iter().any(|completion| {
        completion.label == "ready"
            && completion.kind == CompletionKind::Signal
            && completion.detail.as_deref() == Some("Local symbol")
            && completion.insert_text.is_none()
    }));
    let keyword_completions = workspace.completions(file, at(text, "always") + TextSize::from(3));
    assert!(keyword_completions.iter().any(|completion| {
        completion.label == "always"
            && completion.kind == CompletionKind::Keyword
            && completion.detail.as_deref() == Some("Keyword")
            && completion.insert_text.is_none()
    }));
}

#[test]
fn lucid_hover_reports_local_symbol_declaration_and_range() {
    let text = "module top () {\n    sig ready\n    always { ready = ready + 1 }\n}\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "top.luc", text);

    let hover = workspace
        .hover(file, at(text, "ready =") + TextSize::from(1))
        .expect("hover for local symbol");
    assert_eq!(hover.text, "local symbol ready");
    assert_eq!(hover.range.start(), at(text, "ready ="));
    let declaration = hover.declaration.expect("declaration line");
    assert_eq!(declaration.line, "sig ready");
    assert_eq!(declaration.language, Language::Lucid);
}

#[test]
fn global_and_local_enum_variants_resolve_to_declarations() {
    let globals = "global States {\n    enum Mode { IDLE, ACTIVE }\n}\n";
    let top = "module top (input clk, output led) {\n    enum Local { OFF, ON }\n    sig mode[2]\n    always {\n        mode = States.Mode.ACTIVE\n        led = Local.ON\n    }\n}\n";
    let mut workspace = Workspace::new();
    let globals_file = add_lucid(&mut workspace, "globals.luc", globals);
    let top_file = add_lucid(&mut workspace, "top.luc", top);

    let global_enum_decl = workspace
        .definition(top_file, at(top, "Mode.ACTIVE"))
        .expect("global enum base definition");
    assert_eq!(global_enum_decl.file, globals_file);

    let global_variant_decl = workspace
        .definition(top_file, at(top, "ACTIVE"))
        .expect("global enum variant definition");
    assert_eq!(global_variant_decl.file, globals_file);
    assert_eq!(
        &globals[usize::from(global_variant_decl.range.start())
            ..usize::from(global_variant_decl.range.end())],
        "ACTIVE"
    );

    let local_variant_decl = workspace
        .definition(top_file, at(top, "ON"))
        .expect("local enum variant definition");
    assert_eq!(local_variant_decl.file, top_file);
    assert_eq!(
        &top[usize::from(local_variant_decl.range.start())
            ..usize::from(local_variant_decl.range.end())],
        "ON"
    );
}

#[test]
fn global_and_local_enum_variants_provide_hover() {
    let globals = "global States {\n    enum Mode { IDLE, ACTIVE }\n}\n";
    let top = "module top (input clk, output led) {\n    enum Local { OFF, ON }\n    sig mode[2]\n    always {\n        mode = States.Mode.ACTIVE\n        led = Local.ON\n    }\n}\n";
    let mut workspace = Workspace::new();
    add_lucid(&mut workspace, "globals.luc", globals);
    let top_file = add_lucid(&mut workspace, "top.luc", top);

    let global_hover = workspace
        .hover(top_file, at(top, "ACTIVE") + TextSize::from(1))
        .expect("hover on global enum variant");
    assert_eq!(global_hover.text, "enum variant ACTIVE");
    assert_eq!(
        global_hover.declaration.unwrap().line,
        "enum Mode { IDLE, ACTIVE }"
    );

    let local_hover = workspace
        .hover(top_file, at(top, "Local.ON") + TextSize::from(6))
        .expect("hover on local enum variant");
    assert_eq!(
        local_hover.declaration.unwrap().line,
        "enum Local { OFF, ON }"
    );
}

#[test]
fn completion_in_systemverilog_offers_indexed_modules() {
    let mut workspace = Workspace::new();
    workspace
        .upsert_file(
            "counter.sv",
            "module counter; endmodule\n",
            FileRole::Source,
        )
        .unwrap();
    let top = "module top; counter instance(); endmodule\n";
    let file = workspace
        .upsert_file("top.sv", top, FileRole::Source)
        .unwrap();

    let completions = workspace.completions(file, at(top, "counter") + TextSize::from(3));
    assert!(completions.iter().any(|completion| {
        completion.label == "counter"
            && completion.kind == CompletionKind::Module
            && completion.detail.as_deref() == Some("Module")
            && completion.insert_text.is_none()
    }));
}

#[test]
fn lucid_port_rename_updates_header_connections_and_instance_member_references() {
    let child = "module child (input data) {}\n";
    let top = "module top () {\n    sig input_data\n    child u (.data(input_data))\n    sig result = u.data\n}\n";
    let mut workspace = Workspace::new();
    let child_file = add_lucid(&mut workspace, "child.luc", child);
    let top_file = add_lucid(&mut workspace, "top.luc", top);
    let key = SymbolKey::Port("child".into(), "data".into());

    let occurrences = ranges_for(&mut workspace, &key);
    assert_eq!(occurrences.len(), 3, "{occurrences:#?}");
    assert!(
        occurrences
            .iter()
            .any(|(file, _, decl)| *file == child_file && *decl)
    );
    assert!(
        occurrences
            .iter()
            .any(|(file, _, decl)| *file == top_file && !*decl)
    );

    let edits = workspace
        .rename(top_file, at(top, ".data") + TextSize::from(1), "payload")
        .unwrap();
    assert_eq!(edits.len(), 3);
}

#[test]
fn module_rename_links_lucid_declarations_and_systemverilog_instantiations() {
    let lucid = "module lucid_child () {}\n";
    let sv = "module top; lucid_child u(); endmodule\n";
    let mut workspace = Workspace::new();
    let lucid_file = add_lucid(&mut workspace, "child.luc", lucid);
    let sv_file = workspace
        .upsert_file("top.sv", sv, FileRole::Source)
        .unwrap();
    let key = SymbolKey::Module("lucid_child".into());

    let occurrences = ranges_for(&mut workspace, &key);
    assert_eq!(occurrences.len(), 2, "{occurrences:#?}");
    assert!(
        occurrences
            .iter()
            .any(|(file, _, decl)| *file == lucid_file && *decl)
    );
    assert!(
        occurrences
            .iter()
            .any(|(file, _, decl)| *file == sv_file && !*decl)
    );
    assert_eq!(
        workspace
            .rename(sv_file, at(sv, "lucid_child"), "renamed_child")
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn systemverilog_port_rename_updates_lucid_connections() {
    let sv = "module external_child(input logic data); endmodule\n";
    let lucid =
        "module top () {\n    sig input_data\n    external_child u (.data(input_data))\n}\n";
    let mut workspace = Workspace::new();
    let sv_file = workspace
        .upsert_file("child.sv", sv, FileRole::Source)
        .unwrap();
    let lucid_file = add_lucid(&mut workspace, "top.luc", lucid);
    let key = SymbolKey::Port("external_child".into(), "data".into());
    let occurrences = ranges_for(&mut workspace, &key);

    assert!(
        occurrences
            .iter()
            .any(|(file, _, decl)| *file == sv_file && *decl)
    );
    assert!(
        occurrences
            .iter()
            .any(|(file, _, decl)| *file == lucid_file && !*decl)
    );
    assert_eq!(
        workspace
            .rename(sv_file, at(sv, "data"), "payload")
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn systemverilog_local_signal_supports_rename() {
    let text = "module top; logic internal_data; assign internal_data = internal_data; endmodule\n";
    let mut workspace = Workspace::new();
    let file = workspace
        .upsert_file("top.sv", text, FileRole::Source)
        .unwrap();
    let declaration = workspace
        .symbol_occurrences()
        .into_iter()
        .find(|occurrence| {
            occurrence.file == file
                && occurrence.decl
                && text[usize::from(occurrence.range.start())..].starts_with("internal_data")
        })
        .expect("local signal declaration");

    assert_eq!(
        workspace
            .references(file, at(text, "internal_data ="))
            .len(),
        3
    );
    assert_eq!(
        workspace
            .rename(file, at(text, "internal_data;"), "renamed_data")
            .unwrap()
            .len(),
        3
    );
    assert!(matches!(declaration.key, SymbolKey::SvLocal(_, _, _)));
}

#[test]
fn repeat_variables_have_separate_block_scopes() {
    let text = "module top () {\n    always {\n        repeat (i, 2) {\n            i = i + 1\n        }\n        repeat (i, 2) {\n            i = i + 1\n        }\n    }\n}\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "repeat.luc", text);
    let variables: Vec<_> = workspace
        .symbol_occurrences()
        .into_iter()
        .filter(|occurrence| occurrence.file == file && occurrence.decl)
        .filter(|occurrence| matches!(occurrence.key, SymbolKey::LucidLocal(_, _)))
        .filter(|occurrence| text[usize::from(occurrence.range.start())..].starts_with('i'))
        .collect();
    assert_eq!(variables.len(), 2, "{variables:#?}");
    assert_ne!(variables[0].key, variables[1].key);

    for variable in variables {
        assert_eq!(ranges_for(&mut workspace, &variable.key).len(), 3);
    }
}

#[test]
fn parameters_and_global_constants_have_definition_references_and_rename() {
    let child = "module child #(WIDTH = 8) (input data[WIDTH]) {}\n";
    let globals = "global G { const VALUE = 1 }\nmodule top () {\n    sig data = G.VALUE\n}\n";
    let mut workspace = Workspace::new();
    let child_file = add_lucid(&mut workspace, "child.luc", child);
    let globals_file = add_lucid(&mut workspace, "globals.luc", globals);

    let parameter = SymbolKey::Param("child".into(), "WIDTH".into());
    assert_eq!(ranges_for(&mut workspace, &parameter).len(), 2);
    assert_eq!(
        workspace
            .rename(child_file, at(child, "WIDTH"), "DEPTH")
            .unwrap()
            .len(),
        2
    );

    let global = SymbolKey::Global("G".into(), "VALUE".into());
    assert_eq!(ranges_for(&mut workspace, &global).len(), 2);
    assert_eq!(
        workspace
            .rename(globals_file, at(globals, "VALUE"), "RESULT")
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn external_only_declarations_are_not_rename_targets() {
    let stub = "module external_child (input data) {}\n";
    let source =
        "module top () {\n    sig input_data\n    external_child u (.data(input_data))\n}\n";
    let mut workspace = Workspace::new();
    workspace
        .upsert_file("stubs/external_child.luc", stub, FileRole::Extern)
        .unwrap();
    let source_file = add_lucid(&mut workspace, "top.luc", source);

    assert!(
        workspace
            .rename(source_file, at(source, "external_child"), "renamed_child")
            .is_err()
    );
    assert!(
        workspace
            .rename(
                source_file,
                at(source, ".data") + TextSize::from(1),
                "payload"
            )
            .is_err()
    );
}

#[test]
fn library_component_declarations_are_definition_targets_but_read_only() {
    let component = "module counter (input clk, output value[8]) {\n    always {\n        value = 0\n    }\n}\n";
    let sv_component = "module sv_counter (input clk); endmodule\n";
    let source = "module top (input clk) {\n    sig result[8]\n    counter ctr (.clk(clk))\n    sv_counter svc (.clk(clk))\n    always {\n        result = ctr.value\n    }\n}\n";
    let mut workspace = Workspace::new();
    let component_file = workspace
        .upsert_file(
            "alchitry-component:/Timing/counter.luc",
            component,
            FileRole::Library,
        )
        .unwrap();
    let sv_file = workspace
        .upsert_file(
            "alchitry-component:/Timing/sv_counter.v",
            sv_component,
            FileRole::Library,
        )
        .unwrap();
    let source_file = add_lucid(&mut workspace, "top.luc", source);

    let module = workspace
        .definition(source_file, at(source, "counter ctr"))
        .expect("component module definition");
    assert_eq!(module.file, component_file);
    assert!(module.decl);
    assert_eq!(
        &component[usize::from(module.range.start())..usize::from(module.range.end())],
        "counter"
    );

    let port = workspace
        .definition(source_file, at(source, "value"))
        .expect("component port definition");
    assert_eq!(port.file, component_file);

    let sv_module = workspace
        .definition(source_file, at(source, "sv_counter"))
        .expect("SV component module definition");
    assert_eq!(sv_module.file, sv_file);

    let error = workspace
        .rename(source_file, at(source, "counter ctr"), "renamed")
        .unwrap_err();
    assert!(error.contains("read-only"), "{error}");
    assert!(
        workspace
            .rename(source_file, at(source, ".clk") + TextSize::from(1), "clock")
            .is_err()
    );
    assert!(
        workspace
            .rename(source_file, at(source, "result"), "total")
            .is_ok()
    );
}

#[test]
fn symbol_index_refreshes_when_an_open_file_changes() {
    let before = "module top () { sig old_name }\n";
    let after = "module top () { sig new_name }\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "top.luc", before);

    assert!(
        workspace
            .symbol_occurrences()
            .iter()
            .any(|occurrence| before[usize::from(occurrence.range.start())..]
                .starts_with("old_name"))
    );

    workspace
        .upsert_file("top.luc", after, FileRole::Source)
        .unwrap();
    assert!(
        workspace
            .symbol_occurrences()
            .iter()
            .all(|occurrence| !after[usize::from(occurrence.range.start())..]
                .starts_with("old_name"))
    );
    assert!(
        workspace
            .symbol_occurrences()
            .iter()
            .any(|occurrence| occurrence.file == file
                && after[usize::from(occurrence.range.start())..].starts_with("new_name"))
    );
}

#[test]
fn shared_assign_block_connection_is_renamed_only_for_one_module_type() {
    let same = "module child (input data) {}\nmodule top () {\n    sig a\n    .data(a) {\n        child first()\n        child second()\n    }\n}\n";
    let mixed = "module child (input data) {}\nmodule other (input data) {}\nmodule top () {\n    sig a\n    .data(a) {\n        child first()\n        other second()\n    }\n}\n";
    let mut same_workspace = Workspace::new();
    let same_file = add_lucid(&mut same_workspace, "same.luc", same);
    let same_edits = same_workspace
        .rename(same_file, at(same, "data)"), "payload")
        .unwrap();
    assert_eq!(same_edits.len(), 2);

    let mut mixed_workspace = Workspace::new();
    let mixed_file = add_lucid(&mut mixed_workspace, "mixed.luc", mixed);
    let mixed_edits = mixed_workspace
        .rename(mixed_file, at(mixed, "data)"), "payload")
        .unwrap();
    assert_eq!(mixed_edits.len(), 1);
}

#[test]
fn rename_rejects_lucid_and_systemverilog_keywords() {
    let lucid = "module top () {\nsig value=1+2\n}\n";
    let sv = "module child; logic a; assign a=1; endmodule\n";
    let mut workspace = Workspace::new();
    let lucid_file = add_lucid(&mut workspace, "top.luc", lucid);
    let sv_file = workspace
        .upsert_file("child.sv", sv, FileRole::Source)
        .unwrap();

    assert!(
        workspace
            .rename(lucid_file, at(lucid, "value"), "module")
            .is_err()
    );
    assert!(
        workspace
            .rename(sv_file, at(sv, "child"), "module")
            .is_err()
    );
}

#[test]
fn format_formats_lucid_and_systemverilog_files() {
    let lucid = "module top () {\nsig value=1+2\n}\n";
    let sv = "module child; logic a; assign a=1; endmodule\n";
    let mut workspace = Workspace::new();
    let lucid_file = add_lucid(&mut workspace, "top.luc", lucid);
    let sv_file = workspace
        .upsert_file("child.sv", sv, FileRole::Source)
        .unwrap();

    assert!(
        workspace
            .format(lucid_file)
            .unwrap()
            .contains("    sig value = 1 + 2")
    );
    assert!(workspace.format(sv_file).unwrap().contains("assign a = 1;"));
    assert_eq!(
        workspace.file(sv_file).unwrap().language,
        Language::SystemVerilog
    );
}

#[test]
fn hover_includes_directions_for_non_ansi_systemverilog_ports() {
    let text = "module decoy (clk);\n    output clk;\nendmodule\nmodule child (clk, data, valid, first, second);\n    input clk;\n    input [7:0] data;\n    output reg valid;\n    input wire [3:0] first, second;\n    always @(posedge clk) valid <= first[0] ^ second[0] ^ data[0];\nendmodule\n";
    let mut workspace = Workspace::new();
    let file = workspace
        .upsert_file("child.sv", text, FileRole::Source)
        .unwrap();

    for (usage, expected) in [
        ("posedge clk", "input clk"),
        ("data[0]", "input [7:0] data"),
        ("valid <=", "output reg valid"),
        ("first[0]", "input wire [3:0] first"),
        ("second[0]", "input wire [3:0] second"),
    ] {
        let hover = workspace
            .hover(
                file,
                at(text, usage) + TextSize::from(if usage.starts_with("posedge") { 8 } else { 1 }),
            )
            .unwrap_or_else(|| panic!("expected a hover on {usage}"));
        assert_eq!(hover.declaration.unwrap().line, expected, "at {usage}");
    }

    let ansi = "module ansi (input logic [3:0] ready);\n    assign ready = 4'b0;\nendmodule\n";
    let ansi_file = workspace
        .upsert_file("ansi.sv", ansi, FileRole::Source)
        .unwrap();
    let hover = workspace
        .hover(ansi_file, at(ansi, "ready =") + TextSize::from(1))
        .expect("ANSI port hover");
    assert_eq!(hover.declaration.unwrap().line, "input logic [3:0] ready");
}

#[test]
fn hover_describes_lucid_builtin_functions() {
    let lucid = "module top () {\n    const WIDTH = $clog2(16)\n    sig resized[8]\n    always {\n        resized = $resize(WIDTH, 8)\n    }\n}\n";
    let mut workspace = Workspace::new();
    let lucid_file = add_lucid(&mut workspace, "top.luc", lucid);

    for (needle, signature, description, arguments) in [
        (
            "$clog2",
            "$clog2(expr)",
            "Calculates ceiling log base 2",
            "expr",
        ),
        (
            "$resize",
            "$resize(expr, size)",
            "Resizes a value",
            "expr — a value; size — a constant width.",
        ),
    ] {
        let hover = workspace
            .hover(lucid_file, at(lucid, needle) + TextSize::from(2))
            .unwrap_or_else(|| panic!("expected a Lucid hover for {needle}"));
        assert_eq!(hover.text, format!("function {needle}"));
        let declaration = hover.declaration.expect("function signature");
        assert_eq!(declaration.line, signature);
        assert_eq!(declaration.language, Language::Lucid);
        let detail = declaration
            .detail
            .expect("function description and arguments");
        assert!(detail.contains(description), "{detail}");
        assert!(
            detail.contains(&format!("Arguments: {arguments}")),
            "{detail}"
        );
    }

    assert!(
        workspace
            .hover(lucid_file, at(lucid, "module top") + TextSize::from(1))
            .is_none()
    );
}

#[test]
fn hover_describes_systemverilog_builtin_functions() {
    let sv = "module child;\n    localparam WIDTH = $clog2(16);\n    initial $display(\"w=%0d\", WIDTH);\nendmodule\n";
    let mut workspace = Workspace::new();
    let sv_file = workspace
        .upsert_file("child.sv", sv, FileRole::Source)
        .unwrap();

    for (needle, signature) in [
        ("$clog2", "$clog2(expr)"),
        ("$display", "$display(format, args...)"),
    ] {
        let hover = workspace
            .hover(sv_file, at(sv, needle) + TextSize::from(2))
            .unwrap_or_else(|| panic!("expected a SystemVerilog hover for {needle}"));
        let declaration = hover.declaration.expect("SystemVerilog function signature");
        assert_eq!(declaration.line, signature);
        assert_eq!(declaration.language, Language::SystemVerilog);
        assert!(declaration.detail.unwrap().contains("Arguments:"));
    }
}

#[test]
fn hover_ignores_sv_dollar_tokens_in_strings_comments_and_unknown_calls() {
    let sv = "// $display\n/* $bits */\nmodule child;\n    localparam WIDTH = 4;\n    initial $display(\"escaped \\\"$clog2\\\"\", WIDTH);\n    initial $mystery(WIDTH);\nendmodule\n";
    let mut workspace = Workspace::new();
    let sv_file = workspace
        .upsert_file("child.sv", sv, FileRole::Source)
        .unwrap();

    assert!(
        workspace
            .hover(sv_file, at(sv, "$clog2") + TextSize::from(2))
            .is_none(),
        "function-like text in a string with escaped quotes must not produce a hover"
    );
    assert!(
        workspace
            .hover(sv_file, at(sv, "// $display") + TextSize::from(3))
            .is_none(),
        "function-like text in a line comment must not produce a hover"
    );
    assert!(
        workspace
            .hover(sv_file, at(sv, "/* $bits") + TextSize::from(4))
            .is_none(),
        "function-like text in a block comment must not produce a hover"
    );
    assert!(
        workspace
            .hover(sv_file, at(sv, "$mystery") + TextSize::from(2))
            .is_none_or(|hover| !hover.text.starts_with("function "))
    );
}

const HOVER_CHILD: &str = "module child #(\n    DIV = 4 : DIV > 1 // divider\n)(\n    input clk, // clock\n    output out[2]\n) {\n    always { out = {clk, clk} }\n}\n";
const HOVER_TOP: &str = "module top (\n    input clk, // 100MHz\n    output led[8]\n) {\n    const LIMIT = 16 // max\n    sig ready[8] = 8b0 // ready signal\n    dff counter[24] (\n        .clk(clk),\n        #INIT(0)\n    ) // counter\n    child u (.clk(clk))\n    always {\n        counter.d = counter.q + ready + u.out + LIMIT\n        led = counter.q[7:0]\n    }\n}\n";

#[test]
fn hover_skips_declaration_sites() {
    let mut workspace = Workspace::new();
    let child_file = add_lucid(&mut workspace, "child.luc", HOVER_CHILD);
    let top_file = add_lucid(&mut workspace, "top.luc", HOVER_TOP);

    assert!(
        workspace
            .hover(top_file, at(HOVER_TOP, "ready[8]") + TextSize::from(1))
            .is_none()
    );
    assert!(
        workspace
            .hover(top_file, at(HOVER_TOP, "counter[24]") + TextSize::from(1))
            .is_none()
    );
    assert!(
        workspace
            .hover(
                top_file,
                at(HOVER_TOP, "clk, // 100MHz") + TextSize::from(1)
            )
            .is_none()
    );
    assert!(
        workspace
            .hover(top_file, at(HOVER_TOP, "LIMIT = 16") + TextSize::from(1))
            .is_none()
    );
    assert!(
        workspace
            .hover(child_file, at(HOVER_CHILD, "DIV = 4") + TextSize::from(1))
            .is_none()
    );
}

#[test]
fn hover_formats_clean_lucid_declarations_at_usage_sites() {
    let mut workspace = Workspace::new();
    add_lucid(&mut workspace, "child.luc", HOVER_CHILD);
    let top_file = add_lucid(&mut workspace, "top.luc", HOVER_TOP);

    let sig_hover = workspace
        .hover(top_file, at(HOVER_TOP, "+ ready") + TextSize::from(3))
        .expect("hover at signal usage");
    assert_eq!(sig_hover.declaration.unwrap().line, "sig ready[8]");

    let dff_hover = workspace
        .hover(top_file, at(HOVER_TOP, "counter.d =") + TextSize::from(1))
        .expect("hover at dff usage");
    assert_eq!(dff_hover.declaration.unwrap().line, "dff counter[24]");

    let port_hover = workspace
        .hover(top_file, at(HOVER_TOP, ".clk(clk))") + TextSize::from(6))
        .expect("hover at port usage");
    assert_eq!(port_hover.declaration.unwrap().line, "input clk");

    let led_hover = workspace
        .hover(top_file, at(HOVER_TOP, "led = counter") + TextSize::from(1))
        .expect("hover at output port usage");
    assert_eq!(led_hover.declaration.unwrap().line, "output led[8]");

    let const_hover = workspace
        .hover(top_file, at(HOVER_TOP, "LIMIT\n") + TextSize::from(1))
        .expect("hover at const usage");
    assert_eq!(const_hover.declaration.unwrap().line, "const LIMIT = 16");

    let inst_hover = workspace
        .hover(top_file, at(HOVER_TOP, "u.out"))
        .expect("hover at instance usage");
    assert_eq!(inst_hover.declaration.unwrap().line, "child u");
}

#[test]
fn hover_formats_clean_systemverilog_declarations_at_usage_sites() {
    let sv = "module sv_child (\n    input logic [7:0] data, // bus\n    output logic valid\n);\n    logic [3:0] tmp = 0; // local\n    assign valid = |data;\nendmodule\n";
    let mut workspace = Workspace::new();
    let sv_file = workspace
        .upsert_file("sv_child.sv", sv, FileRole::Source)
        .unwrap();

    let sv_port_hover = workspace
        .hover(sv_file, at(sv, "|data") + TextSize::from(2))
        .expect("hover at SV port usage");
    assert_eq!(
        sv_port_hover.declaration.unwrap().line,
        "input logic [7:0] data"
    );
}

#[test]
fn hover_shows_parameter_constraints() {
    let text = "module top #(\n    DIV = 4 : DIV > 1,\n    WIDTH : WIDTH >= 2 && WIDTH <= 16\n)(\n    input clk,\n    output led[WIDTH]\n) {\n    always {\n        led = DIV\n    }\n}\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "top.luc", text);

    let div_hover = workspace
        .hover(file, at(text, "led = DIV") + TextSize::from(6))
        .expect("hover on DIV parameter usage");
    assert_eq!(div_hover.declaration.unwrap().line, "#DIV = 4 : DIV > 1");

    let width_hover = workspace
        .hover(file, at(text, "led[WIDTH]") + TextSize::from(4))
        .expect("hover on WIDTH parameter usage");
    assert_eq!(
        width_hover.declaration.unwrap().line,
        "#WIDTH : WIDTH >= 2 && WIDTH <= 16"
    );
}

const STRUCT_GLOBALS: &str = "global Types {\n    const DATA_W = 8\n    struct inner {\n        flag,\n        code[4]\n    }\n    struct packet {\n        valid,\n        data[DATA_W],\n        sub<inner>\n    }\n}\n";
const STRUCT_TOP: &str = "module top (\n    input clk,\n    input in_pkt<Types.packet>,\n    output out_valid,\n    output out_data[8],\n    output out_flag\n) {\n    struct local_item {\n        signed delta[6],\n        ready\n    }\n    sig item<local_item>\n    dff reg_pkt<Types.packet> (.clk(clk))\n    always {\n        item = <local_item>(.delta(6b0), .ready(1))\n        reg_pkt.d = in_pkt\n        out_valid = reg_pkt.q.valid & item.ready\n        out_data = in_pkt.data\n        out_flag = in_pkt.sub.flag\n        if (item.delta == 0) {\n            out_valid = 0\n        }\n    }\n}\n";

#[test]
fn struct_member_hover_covers_local_and_global_structs() {
    let mut workspace = Workspace::new();
    let globals_file = add_lucid(&mut workspace, "globals.luc", STRUCT_GLOBALS);
    let top_file = add_lucid(&mut workspace, "top.luc", STRUCT_TOP);

    assert!(
        workspace
            .hover(
                globals_file,
                at(STRUCT_GLOBALS, "data[DATA_W]") + TextSize::from(1)
            )
            .is_none()
    );
    assert!(
        workspace
            .hover(top_file, at(STRUCT_TOP, "ready\n") + TextSize::from(1))
            .is_none()
    );

    let valid_hover = workspace
        .hover(
            top_file,
            at(STRUCT_TOP, "reg_pkt.q.valid") + TextSize::from(10),
        )
        .expect("hover on reg_pkt.q.valid");
    let valid_decl = valid_hover.declaration.as_ref().unwrap();
    assert_eq!(valid_decl.line, "struct Types.packet {\n    valid\n}");
    assert_eq!(valid_decl.detail, None);

    let data_hover = workspace
        .hover(top_file, at(STRUCT_TOP, "in_pkt.data") + TextSize::from(7))
        .expect("hover on in_pkt.data");
    let data_decl = data_hover.declaration.as_ref().unwrap();
    assert_eq!(data_decl.line, "struct Types.packet {\n    data[DATA_W]\n}");
    assert_eq!(data_decl.detail, None);

    let flag_hover = workspace
        .hover(
            top_file,
            at(STRUCT_TOP, "in_pkt.sub.flag") + TextSize::from(11),
        )
        .expect("hover on nested member");
    assert_eq!(
        flag_hover.declaration.as_ref().unwrap().line,
        "struct Types.inner {\n    flag\n}"
    );
    assert_eq!(flag_hover.declaration.as_ref().unwrap().detail, None);

    let delta_const_hover = workspace
        .hover(top_file, at(STRUCT_TOP, ".delta(6b0)") + TextSize::from(2))
        .expect("hover on struct literal member");
    assert_eq!(
        delta_const_hover.declaration.as_ref().unwrap().line,
        "struct local_item {\n    signed delta[6]\n}"
    );
    assert_eq!(delta_const_hover.declaration.as_ref().unwrap().detail, None);
}

#[test]
fn struct_member_definition_resolves_local_and_global_structs() {
    let mut workspace = Workspace::new();
    let globals_file = add_lucid(&mut workspace, "globals.luc", STRUCT_GLOBALS);
    let top_file = add_lucid(&mut workspace, "top.luc", STRUCT_TOP);

    let data_def = workspace
        .definition(top_file, at(STRUCT_TOP, "in_pkt.data") + TextSize::from(7))
        .expect("definition for struct member");
    assert_eq!(data_def.file, globals_file);
    assert_eq!(data_def.range.start(), at(STRUCT_GLOBALS, "data[DATA_W]"));

    let ready_def = workspace
        .definition(top_file, at(STRUCT_TOP, "item.ready") + TextSize::from(5))
        .expect("definition for local struct member");
    assert_eq!(ready_def.file, top_file);
    assert_eq!(ready_def.range.start(), at(STRUCT_TOP, "ready\n"));
}

#[test]
fn acf_native_port_references_resolve_and_ignore_prefixed_calls() {
    let top = "module top (input clk, output led[2]) {\n    always { led = 0 }\n}\n";
    let acf = "pin clk C11;\nnative {\n    set_property IOSTANDARD LVCMOS33 [get_ports acf_port(led[0])]\n    # my_acf_port(clk) must be ignored\n}\n";
    let mut workspace = Workspace::new();
    let top_file = add_lucid(&mut workspace, "top.luc", top);
    let acf_file = workspace
        .upsert_file("pins.acf", acf, FileRole::Source)
        .unwrap();
    workspace.set_top(Some("top".to_owned()));

    let led_in_native = at(acf, "acf_port(led[0])") + TextSize::from("acf_port(".len() as u32);
    let def = workspace
        .definition(acf_file, led_in_native)
        .expect("acf_port(led[0]) should resolve to top port");
    assert_eq!(def.file, top_file);
    assert!(def.decl);

    let refs = workspace.references(acf_file, led_in_native);
    assert!(refs.iter().any(|r| r.file == acf_file));
    assert!(refs.iter().any(|r| r.file == top_file && r.decl));

    let edits = workspace.rename(acf_file, led_in_native, "leds").unwrap();
    assert!(edits.iter().any(|(f, _, _)| *f == acf_file));
    assert!(edits.iter().any(|(f, _, _)| *f == top_file));

    let ignored = at(acf, "my_acf_port(clk)") + TextSize::from("my_acf_port(".len() as u32);
    assert!(workspace.definition(acf_file, ignored).is_none());
}

#[test]
fn diagnostic_hover_prioritizes_error_over_warning_and_matches_zero_width_diagnostics() {
    use alchitry_boards::Board;

    // Duplicate driver triggers an error on `err_sig`, which also has unused/other checks;
    // hover must report `error: ...`.
    let text = "module top (input clk, output led) {\n    sig err_sig[4]\n    always {\n        err_sig = 4b0\n        led = clk\n    }\n    always {\n        err_sig = 4b1\n    }\n}\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "top.luc", text);
    let offset = TextSize::from(text.rfind("err_sig =").unwrap() as u32 + 2);
    let hover = workspace.hover(file, offset).expect("diagnostic hover");
    assert!(hover.declaration.is_none());
    assert!(hover.text.starts_with("error: "), "{}", hover.text);

    // Native constraint file emits a zero-width C0999 Info diagnostic at offset 0.
    workspace.set_board(Some(Board::Au));
    let xdc = workspace
        .upsert_file(
            "pins.xdc",
            "set_property PACKAGE_PIN N14 [get_ports clk]\n",
            FileRole::Source,
        )
        .unwrap();
    let info_hover = workspace
        .hover(xdc, TextSize::from(0))
        .expect("zero-width diagnostic hover at offset 0");
    assert!(info_hover.declaration.is_none());
    assert!(info_hover.text.starts_with("info: "), "{}", info_hover.text);
}

#[test]
fn clean_lucid_declaration_formats_modules_enums_structs_repeats_signed_and_arrays() {
    let child = "module child #(W = 4) (signed input din[W], output dout) {\n    always { dout = din[0] }\n}\n";
    let top = "module top (input clk, output out[4]) {\n\
        struct pkt { a[2], b[2] }\n\
        enum State { S0, S1 }\n\
        signed sig s_val[4]\n\
        sig p<pkt>\n\
        child u[2] (.din(4b0))\n\
        always {\n\
            s_val = 0\n\
            p = <pkt>(.a(2b0), .b(2b0))\n\
            out = s_val + p.a + State.S1 + u.dout[0]\n\
            repeat (idx, 4) {\n\
                out[idx] = s_val[idx]\n\
            }\n\
        }\n\
    }\n";
    let mut workspace = Workspace::new();
    add_lucid(&mut workspace, "child.luc", child);
    let top_file = add_lucid(&mut workspace, "top.luc", top);

    let mod_hover = workspace
        .hover(top_file, at(top, "child u[2]") + TextSize::from(1))
        .expect("module hover");
    assert_eq!(
        mod_hover.declaration.unwrap().line,
        "module child #(W = 4) (signed input din[W], output dout)"
    );

    let struct_hover = workspace
        .hover(top_file, at(top, "sig p<pkt>") + TextSize::from(6))
        .expect("struct hover");
    assert_eq!(
        struct_hover.declaration.unwrap().line,
        "struct pkt { a[2], b[2] }"
    );

    let enum_hover = workspace
        .hover(top_file, at(top, "State.S1") + TextSize::from(1))
        .expect("enum hover");
    assert_eq!(
        enum_hover.declaration.unwrap().line,
        "enum State { S0, S1 }"
    );

    let signed_hover = workspace
        .hover(top_file, at(top, "s_val = 0") + TextSize::from(1))
        .expect("signed sig hover");
    assert_eq!(
        signed_hover.declaration.unwrap().line,
        "signed sig s_val[4]"
    );

    let struct_sig_hover = workspace
        .hover(top_file, at(top, "p = <pkt>"))
        .expect("struct-typed sig hover");
    assert_eq!(struct_sig_hover.declaration.unwrap().line, "sig p<pkt>");

    let array_inst_hover = workspace
        .hover(top_file, at(top, "u.dout"))
        .expect("arrayed inst hover");
    assert_eq!(array_inst_hover.declaration.unwrap().line, "child u[2]");

    let repeat_hover = workspace
        .hover(top_file, at(top, "out[idx]") + TextSize::from(4))
        .expect("repeat var hover");
    assert_eq!(repeat_hover.declaration.unwrap().line, "repeat (idx, 4)");
}

#[test]
fn document_highlights_matches_signals_modules_and_end_boundaries_in_same_file_only() {
    let helper = "module helper (input a, output b) {\n    sig temp\n    always {\n        temp = a\n        b = temp\n    }\n}\n";
    let top = "module top (input clk, output led) {\n    sig temp\n    dff counter[4](.clk(clk))\n    helper inst1 (.a(temp))\n    helper inst2 (.a(counter.q[0]))\n    always {\n        temp = inst1.b\n        counter.d = counter.q + 1\n        led = inst2.b\n    }\n}\n";
    let mut workspace = Workspace::new();
    let helper_file = add_lucid(&mut workspace, "helper.luc", helper);
    let top_file = add_lucid(&mut workspace, "top.luc", top);

    // Local signal `temp` in top.luc highlights only the 3 occurrences in top.luc,
    // including when the caret sits right at the end boundary of `temp`.
    let temp_decl_start = at(top, "sig temp") + TextSize::from(4);
    let temp_decl_end = temp_decl_start + TextSize::from("temp".len() as u32);
    let highlights_start = workspace.document_highlights(top_file, temp_decl_start);
    let highlights_end = workspace.document_highlights(top_file, temp_decl_end);
    assert_eq!(highlights_start.len(), 3);
    assert_eq!(highlights_start, highlights_end);
    assert!(highlights_start.iter().all(|occ| occ.file == top_file));

    // Local signal `temp` in helper.luc is distinct from top.luc's `temp`.
    let helper_temp = workspace.document_highlights(helper_file, at(helper, "temp ="));
    assert_eq!(helper_temp.len(), 3);
    assert!(helper_temp.iter().all(|occ| occ.file == helper_file));

    // DFF `counter` highlights its declaration, `.d`, and `.q` uses.
    let counter_highlights = workspace.document_highlights(top_file, at(top, "counter.d"));
    assert_eq!(counter_highlights.len(), 4);

    // Module name `helper` in top.luc highlights both instantiations in top.luc (not helper.luc).
    let helper_mod_end = at(top, "helper inst1") + TextSize::from("helper".len() as u32);
    let module_highlights = workspace.document_highlights(top_file, helper_mod_end);
    assert_eq!(module_highlights.len(), 2);
    assert!(module_highlights.iter().all(|occ| occ.file == top_file));

    // Instance name `inst1` highlights declaration and member usage.
    let inst_highlights = workspace.document_highlights(top_file, at(top, "inst1.b"));
    assert_eq!(inst_highlights.len(), 2);

    // Keywords, operators, and whitespace return no highlights.
    assert!(
        workspace
            .document_highlights(top_file, at(top, "always"))
            .is_empty()
    );
    assert!(
        workspace
            .document_highlights(top_file, at(top, "= inst1.b"))
            .is_empty()
    );
    assert!(
        workspace
            .document_highlights(top_file, at(top, "    sig temp") + TextSize::from(1))
            .is_empty()
    );

    // SystemVerilog signals and modules also support document highlights.
    let sv = "module sub (input logic a, output logic b);\n    assign b = a;\nendmodule\nmodule sv_top (input logic clk, output logic out);\n    logic mid;\n    sub u1 (.a(clk), .b(mid));\n    sub u2 (.a(mid), .b(out));\nendmodule\n";
    let sv_file = workspace
        .upsert_file("sv_top.sv", sv, FileRole::Source)
        .unwrap();
    let mid_highlights = workspace.document_highlights(
        sv_file,
        at(sv, "logic mid") + TextSize::from("logic mid".len() as u32),
    );
    assert_eq!(mid_highlights.len(), 3);
    let sub_highlights = workspace.document_highlights(sv_file, at(sv, "sub u1"));
    assert_eq!(sub_highlights.len(), 3);
}

#[test]
fn prepare_rename_and_rename_work_at_usage_sites_for_signals_instances_and_ports() {
    let child =
        "module child (input din, output dout) {\n    always {\n        dout = din\n    }\n}\n";
    let top = "module top (input clk, output led) {\n    sig ready\n    child my_inst (.din(ready))\n    always {\n        ready = clk\n        led = my_inst.dout\n    }\n}\n";
    let mut workspace = Workspace::new();
    let child_file = add_lucid(&mut workspace, "child.luc", child);
    let top_file = add_lucid(&mut workspace, "top.luc", top);

    // Signal at usage site (and end boundary)
    let ready_use_end = at(top, "ready = clk") + TextSize::from("ready".len() as u32);
    let target = workspace.prepare_rename(top_file, ready_use_end).unwrap();
    assert_eq!(target.current_name, "ready");
    assert_eq!(target.kind_label, "signal");
    assert_eq!(target.occurrence_count, 3);
    assert_eq!(target.file_count, 1);
    let sig_edits = workspace.rename(top_file, ready_use_end, "valid").unwrap();
    assert_eq!(sig_edits.len(), 3);

    // Module instance at member usage site (`my_inst.dout`)
    let inst_use = at(top, "my_inst.dout") + TextSize::from(2);
    let inst_target = workspace.prepare_rename(top_file, inst_use).unwrap();
    assert_eq!(inst_target.current_name, "my_inst");
    assert_eq!(inst_target.kind_label, "module instance");
    assert_eq!(inst_target.occurrence_count, 2);
    let inst_edits = workspace.rename(top_file, inst_use, "u_child").unwrap();
    assert_eq!(inst_edits.len(), 2);

    // Port from `.din(ready)` connection site across both files
    let port_conn = at(top, ".din(ready)") + TextSize::from(2);
    let port_target = workspace.prepare_rename(top_file, port_conn).unwrap();
    assert_eq!(port_target.current_name, "din");
    assert_eq!(port_target.kind_label, "port");
    assert_eq!(port_target.occurrence_count, 3);
    assert_eq!(port_target.file_count, 2);
    let port_edits = workspace.rename(top_file, port_conn, "data_in").unwrap();
    assert_eq!(port_edits.len(), 3);
    assert!(port_edits.iter().any(|(f, _, _)| *f == child_file));
    assert!(port_edits.iter().any(|(f, _, _)| *f == top_file));

    // Port from `my_inst.dout` member access site across both files
    let dout_use = at(top, "my_inst.dout") + TextSize::from("my_inst.".len() as u32);
    let dout_target = workspace.prepare_rename(top_file, dout_use).unwrap();
    assert_eq!(dout_target.current_name, "dout");
    assert_eq!(dout_target.kind_label, "port");
    assert_eq!(dout_target.occurrence_count, 3);
    assert_eq!(dout_target.file_count, 2);
    let dout_edits = workspace.rename(top_file, dout_use, "data_out").unwrap();
    assert_eq!(dout_edits.len(), 3);
}

#[test]
fn hover_formats_sv_modules_packages_interfaces_structs_system_fns_and_attributes() {
    let pkg = concat!(
        "package net_pkg;\n",
        "    typedef struct packed {\n",
        "        logic valid;\n",
        "        logic [7:0] data;\n",
        "    } frame_t;\n",
        "    localparam int HDR_BITS = 8;\n",
        "endpackage\n",
        "interface link_if;\n",
        "    logic ready;\n",
        "    modport src (input ready);\n",
        "endinterface\n",
        "module sv_alu #(\n",
        "    parameter int WIDTH = 8\n",
        ") (\n",
        "    input logic [WIDTH-1:0] a,\n",
        "    output logic [WIDTH-1:0] y\n",
        ");\n",
        "    localparam int HALF = WIDTH / 2;\n",
        "    logic [HALF-1:0] lo, hi;\n",
        "    assign lo = a[HALF-1:0];\n",
        "    assign hi = a[WIDTH-1:HALF];\n",
        "    assign y = {hi, lo};\n",
        "endmodule\n",
    );
    let top = concat!(
        "module top (input logic [7:0] din, output logic [7:0] dout);\n",
        "    import net_pkg::*;\n",
        "    (* ASYNC_REG = \"TRUE\" *)\n",
        "    (* astli_allow = \"unused-signal\" *)\n",
        "    logic sync_ff;\n",
        "    frame_t pkt;\n",
        "    link_if link ();\n",
        "    sv_alu #(.WIDTH(8)) u_alu (.a(din), .y(dout));\n",
        "    always @(*) begin\n",
        "        pkt.valid = link.ready;\n",
        "        pkt.data = din;\n",
        "    end\n",
        "    initial begin\n",
        "        int val;\n",
        "        string s;\n",
        "        s = $sformatf(\"%0d\", $urandom_range(10, 0));\n",
        "        void'($value$plusargs(\"SEED=%d\", val));\n",
        "    end\n",
        "endmodule\n",
    );
    let mut ws = Workspace::new();
    let pkg_file = ws.upsert_file("net_pkg.sv", pkg, FileRole::Source).unwrap();
    let top_file = ws.upsert_file("top.sv", top, FileRole::Source).unwrap();

    // Multi-line SV module header without body leak.
    let mod_hover = ws
        .hover(top_file, at(top, "sv_alu #(") + TextSize::from(2))
        .expect("SV module hover");
    let mod_decl = mod_hover.declaration.expect("SV module decl");
    assert!(
        mod_decl.line.starts_with("module sv_alu #("),
        "{}",
        mod_decl.line
    );
    assert!(
        !mod_decl.line.contains("assign lo"),
        "body leaked: {}",
        mod_decl.line
    );

    // Interface and package hover with summary detail.
    let iface_hover = ws
        .hover(top_file, at(top, "link_if link") + TextSize::from(2))
        .expect("SV interface hover");
    let iface_decl = iface_hover.declaration.expect("SV interface decl");
    assert_eq!(iface_decl.line, "interface link_if");
    assert!(
        iface_decl
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("src"),
        "{:?}",
        iface_decl.detail
    );

    let pkg_hover = ws
        .hover(top_file, at(top, "net_pkg::*") + TextSize::from(2))
        .expect("SV package hover");
    let pkg_decl = pkg_hover.declaration.expect("SV package decl");
    assert_eq!(pkg_decl.line, "package net_pkg");

    // Multi-declarator signal isolation + evaluated bit width on `hi`.
    let hi_hover = ws
        .hover(pkg_file, at(pkg, "assign hi =") + TextSize::from(7))
        .expect("SV multi-declarator hover");
    let hi_decl = hi_hover.declaration.expect("hi decl");
    assert_eq!(hi_decl.line, "logic [HALF-1:0] hi");
    assert!(
        hi_decl
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("4-bit"),
        "{:?}",
        hi_decl.detail
    );

    // Struct field hover (`pkt.data`).
    let field_hover = ws
        .hover(top_file, at(top, "pkt.data") + TextSize::from(5))
        .expect("SV struct field hover");
    let field_decl = field_hover.declaration.expect("field decl");
    assert_eq!(field_decl.line, "logic [7:0] data");
    assert!(
        field_decl
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("frame_t"),
        "{:?}",
        field_decl.detail
    );

    // Newly added SV system functions.
    for needle in ["$sformatf", "$urandom_range", "$value$plusargs"] {
        let hover = ws
            .hover(top_file, at(top, needle) + TextSize::from(2))
            .unwrap_or_else(|| panic!("expected hover for {needle}"));
        assert_eq!(hover.text, format!("function {needle}"));
    }

    // SV synthesis & lint attribute hover + non-attribute `always @(*)`.
    let async_hover = ws
        .hover(top_file, at(top, "ASYNC_REG") + TextSize::from(2))
        .expect("ASYNC_REG attribute hover");
    assert_eq!(async_hover.text, "attribute (* ASYNC_REG *)");
    assert!(async_hover.declaration.unwrap().line.contains("ASYNC_REG"));

    let allow_hover = ws
        .hover(top_file, at(top, "astli_allow") + TextSize::from(2))
        .expect("astli_allow attribute hover");
    assert_eq!(allow_hover.text, "attribute (* astli_allow *)");

    let star_hover = ws.hover(top_file, at(top, "@(*)") + TextSize::from(2));
    assert!(
        star_hover
            .as_ref()
            .is_none_or(|h| !h.text.starts_with("attribute ")),
        "always @(*) must not trigger SV attribute hover: {star_hover:?}"
    );
}
