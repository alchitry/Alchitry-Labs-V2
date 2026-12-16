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
fn completion_and_hover_share_lucid_symbols_keywords_and_ranges() {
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
fn enum_values_support_definition_and_hover_and_acf_pins_are_not_definitions() {
    let globals = "global States {\n    enum Mode { IDLE, ACTIVE }\n}\n";
    let top = "module top (input clk, output led) {\n    enum Local { OFF, ON }\n    sig mode[2]\n    always {\n        mode = States.Mode.ACTIVE\n        led = Local.ON\n    }\n}\n";
    let acf = "pin clk C11;\npin led D12;\n";
    let mut workspace = Workspace::new();
    let globals_file = add_lucid(&mut workspace, "globals.luc", globals);
    let top_file = add_lucid(&mut workspace, "top.luc", top);
    let acf_file = workspace
        .upsert_file("pins.acf", acf, FileRole::Source)
        .unwrap();
    workspace.set_top(Some("top".to_owned()));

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

    let port_def = workspace
        .definition(acf_file, at(acf, "clk"))
        .expect("ACF port name jumps to declaration");
    assert_eq!(port_def.file, top_file);
    assert!(
        workspace.definition(acf_file, at(acf, "C11")).is_none(),
        "ACF pin name must not be ctrl+clickable"
    );
    assert!(
        workspace.definition(acf_file, at(acf, "D12")).is_none(),
        "ACF pin name must not be ctrl+clickable"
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
    assert!(matches!(declaration.key, SymbolKey::SvLocal(_, _)));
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
fn rejects_language_keywords_and_formats_both_file_types() {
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
        ("first[0]", "input wire [3:0] first, second"),
        ("second[0]", "input wire [3:0] first, second"),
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
fn hover_describes_lucid_and_systemverilog_builtin_functions() {
    let lucid = "module top () {\n    const WIDTH = $clog2(16)\n    sig resized[8]\n    always {\n        resized = $resize(WIDTH, 8)\n    }\n}\n";
    let sv = "// $display\nmodule child;\n    localparam WIDTH = $clog2(16);\n    initial $display(\"width=$clog2\", WIDTH);\n    initial $mystery(WIDTH);\nendmodule\n";
    let mut workspace = Workspace::new();
    let lucid_file = add_lucid(&mut workspace, "top.luc", lucid);
    let sv_file = workspace
        .upsert_file("child.sv", sv, FileRole::Source)
        .unwrap();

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

    for (needle, signature) in [
        ("$clog2", "$clog2(expr)"),
        ("$display", "$display(format, args...)"),
    ] {
        let offset = if needle == "$display" {
            at(sv, "initial $display") + TextSize::from(10)
        } else {
            at(sv, needle) + TextSize::from(2)
        };
        let hover = workspace
            .hover(sv_file, offset)
            .unwrap_or_else(|| panic!("expected a SystemVerilog hover for {needle}"));
        let declaration = hover.declaration.expect("SystemVerilog function signature");
        assert_eq!(declaration.line, signature);
        assert_eq!(declaration.language, Language::SystemVerilog);
        assert!(declaration.detail.unwrap().contains("Arguments:"));
    }

    assert!(
        workspace
            .hover(sv_file, at(sv, "width=$clog2") + TextSize::from(8))
            .is_none(),
        "function-like text in a string must not produce a hover"
    );
    assert!(
        workspace
            .hover(sv_file, at(sv, "// $display") + TextSize::from(3))
            .is_none(),
        "function-like text in a comment must not produce a hover"
    );
    assert!(
        workspace
            .hover(sv_file, at(sv, "$mystery") + TextSize::from(2))
            .is_none_or(|hover| !hover.text.starts_with("function "))
    );

    assert!(
        workspace
            .hover(lucid_file, at(lucid, "module top") + TextSize::from(1))
            .is_none()
    );
}

#[test]
fn hover_skips_declaration_sites_and_formats_clean_declarations() {
    let child = "module child #(\n    DIV = 4 : DIV > 1 // divider\n)(\n    input clk, // clock\n    output out[2]\n) {\n    always { out = {clk, clk} }\n}\n";
    let top = "module top (\n    input clk, // 100MHz\n    output led[8]\n) {\n    const LIMIT = 16 // max\n    sig ready[8] = 8b0 // ready signal\n    dff counter[24] (\n        .clk(clk),\n        #INIT(0)\n    ) // counter\n    child u (.clk(clk))\n    always {\n        ready = LIMIT\n        counter.d = counter.q + ready + u.out\n        led = counter.q[7:0]\n    }\n}\n";
    let sv = "module sv_child (\n    input logic [7:0] data, // bus\n    output logic valid\n);\n    logic [3:0] tmp = 0; // local\n    assign valid = |data;\nendmodule\n";

    let mut workspace = Workspace::new();
    let child_file = add_lucid(&mut workspace, "child.luc", child);
    let top_file = add_lucid(&mut workspace, "top.luc", top);
    let sv_file = workspace
        .upsert_file("sv_child.sv", sv, FileRole::Source)
        .unwrap();

    // Declaration sites without diagnostics must not produce hover tooltips.
    assert!(
        workspace
            .hover(top_file, at(top, "ready[8]") + TextSize::from(1))
            .is_none(),
        "signal declaration site should not show hover tooltip"
    );
    assert!(
        workspace
            .hover(top_file, at(top, "counter[24]") + TextSize::from(1))
            .is_none(),
        "dff declaration site should not show hover tooltip"
    );
    assert!(
        workspace
            .hover(top_file, at(top, "clk, // 100MHz") + TextSize::from(1))
            .is_none(),
        "port declaration site should not show hover tooltip"
    );
    assert!(
        workspace
            .hover(top_file, at(top, "LIMIT = 16") + TextSize::from(1))
            .is_none(),
        "const declaration site should not show hover tooltip"
    );
    assert!(
        workspace
            .hover(child_file, at(child, "DIV = 4") + TextSize::from(1))
            .is_none(),
        "param declaration site should not show hover tooltip"
    );

    // Usage sites must show cleaned-up declarations without comments or extra connections.
    let sig_hover = workspace
        .hover(top_file, at(top, "ready = LIMIT") + TextSize::from(1))
        .expect("hover at signal usage");
    assert_eq!(sig_hover.declaration.unwrap().line, "sig ready[8]");

    let dff_hover = workspace
        .hover(top_file, at(top, "counter.d =") + TextSize::from(1))
        .expect("hover at dff usage");
    assert_eq!(dff_hover.declaration.unwrap().line, "dff counter[24]");

    let port_hover = workspace
        .hover(top_file, at(top, ".clk(clk))") + TextSize::from(6))
        .expect("hover at port usage");
    assert_eq!(port_hover.declaration.unwrap().line, "input clk");

    let led_hover = workspace
        .hover(top_file, at(top, "led = counter") + TextSize::from(1))
        .expect("hover at output port usage");
    assert_eq!(led_hover.declaration.unwrap().line, "output led[8]");

    let const_hover = workspace
        .hover(top_file, at(top, "LIMIT\n") + TextSize::from(1))
        .expect("hover at const usage");
    assert_eq!(const_hover.declaration.unwrap().line, "const LIMIT = 16");

    let inst_hover = workspace
        .hover(top_file, at(top, "u.out") + TextSize::from(0))
        .expect("hover at instance usage");
    assert_eq!(inst_hover.declaration.unwrap().line, "child u");

    let sv_port_hover = workspace
        .hover(sv_file, at(sv, "|data") + TextSize::from(2))
        .expect("hover at SV port usage");
    assert_eq!(
        sv_port_hover.declaration.unwrap().line,
        "input logic [7:0] data"
    );
}

#[cfg(feature = "lsp")]
#[test]
fn hover_prioritizes_highest_severity_diagnostic_and_formats_markdown() {
    use alchitry_project::lsp_convert::{LineIndex, to_lsp_hover};
    use lsp_types::{HoverContents, MarkupKind};

    let text = "module top (input clk, output led) {\n    sig err_sig[4]\n    always {\n        err_sig = 4b0\n    }\n    always {\n        err_sig = 4b1\n    }\n}\n";
    let mut workspace = Workspace::new();
    let file = add_lucid(&mut workspace, "top.luc", text);
    let err_offset = TextSize::from(text.rfind("err_sig =").unwrap() as u32 + 2);
    let hover = workspace
        .hover(file, err_offset)
        .expect("diagnostic hover on err_sig");
    assert!(hover.declaration.is_none());
    assert!(hover.text.starts_with("error: "), "{}", hover.text);
    let lsp_hover = to_lsp_hover(&LineIndex::new(text), &hover);
    match lsp_hover.contents {
        HoverContents::Markup(markup) => {
            assert_eq!(markup.kind, MarkupKind::Markdown);
            assert!(markup.value.starts_with("**Error:** "));
            assert!(markup.value.contains("err\\_sig"));
        }
        other => panic!("expected markdown diagnostic hover, got {other:?}"),
    }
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

#[test]
fn struct_member_hover_and_definition_cover_local_and_global_structs() {
    let globals = "global Types {\n    const DATA_W = 8\n    struct inner {\n        flag,\n        code[4]\n    }\n    struct packet {\n        valid,\n        data[DATA_W],\n        sub<inner>\n    }\n}\n";
    let top = "module top (\n    input clk,\n    input in_pkt<Types.packet>,\n    output out_valid,\n    output out_data[8],\n    output out_flag\n) {\n    struct local_item {\n        signed delta[6],\n        ready\n    }\n    sig item<local_item>\n    dff reg_pkt<Types.packet> (.clk(clk))\n    always {\n        item = <local_item>(.delta(6b0), .ready(1))\n        reg_pkt.d = in_pkt\n        out_valid = reg_pkt.q.valid & item.ready\n        out_data = in_pkt.data\n        out_flag = in_pkt.sub.flag\n        if (item.delta == 0) {\n            out_valid = 0\n        }\n    }\n}\n";

    let mut workspace = Workspace::new();
    let globals_file = add_lucid(&mut workspace, "globals.luc", globals);
    let top_file = add_lucid(&mut workspace, "top.luc", top);

    // Declaration sites must not show hover.
    assert!(
        workspace
            .hover(
                globals_file,
                at(globals, "data[DATA_W]") + TextSize::from(1)
            )
            .is_none()
    );
    assert!(
        workspace
            .hover(top_file, at(top, "ready\n") + TextSize::from(1))
            .is_none()
    );

    // Usage site on global struct 1-bit member via dff.q.valid
    let valid_hover = workspace
        .hover(top_file, at(top, "reg_pkt.q.valid") + TextSize::from(10))
        .expect("hover on reg_pkt.q.valid");
    let valid_decl = valid_hover.declaration.as_ref().unwrap();
    assert_eq!(valid_decl.line, "struct Types.packet {\n    valid\n}");
    assert_eq!(valid_decl.detail, None);

    // Usage site on global struct evaluated-width member via port
    let data_hover = workspace
        .hover(top_file, at(top, "in_pkt.data") + TextSize::from(7))
        .expect("hover on in_pkt.data");
    let data_decl = data_hover.declaration.as_ref().unwrap();
    assert_eq!(data_decl.line, "struct Types.packet {\n    data[DATA_W]\n}");
    assert_eq!(data_decl.detail, None);

    // Nested struct member
    let flag_hover = workspace
        .hover(top_file, at(top, "in_pkt.sub.flag") + TextSize::from(11))
        .expect("hover on nested member");
    assert_eq!(
        flag_hover.declaration.as_ref().unwrap().line,
        "struct Types.inner {\n    flag\n}"
    );
    assert_eq!(flag_hover.declaration.as_ref().unwrap().detail, None);

    // Local struct signed member via struct constant `.delta(...)` and signal `.delta`
    let delta_const_hover = workspace
        .hover(top_file, at(top, ".delta(6b0)") + TextSize::from(2))
        .expect("hover on struct literal member");
    assert_eq!(
        delta_const_hover.declaration.as_ref().unwrap().line,
        "struct local_item {\n    signed delta[6]\n}"
    );
    assert_eq!(delta_const_hover.declaration.as_ref().unwrap().detail, None);

    // Go-to-definition from struct member opens struct declaration in globals.luc / top.luc.
    let data_def = workspace
        .definition(top_file, at(top, "in_pkt.data") + TextSize::from(7))
        .expect("definition for struct member");
    assert_eq!(data_def.file, globals_file);
    assert_eq!(data_def.range.start(), at(globals, "data[DATA_W]"));

    let ready_def = workspace
        .definition(top_file, at(top, "item.ready") + TextSize::from(5))
        .expect("definition for local struct member");
    assert_eq!(ready_def.file, top_file);
    assert_eq!(ready_def.range.start(), at(top, "ready\n"));
}

#[cfg(feature = "lsp")]
#[test]
fn struct_member_hover_formats_without_width_detail() {
    use alchitry_project::lsp_convert::{LineIndex, to_lsp_hover};
    use lsp_types::{HoverContents, MarkupKind};

    let globals = "global Types {\n    struct packet {\n        data[8]\n    }\n}\n";
    let top = "module top (\n    input in_pkt<Types.packet>,\n    output out_data[8]\n) {\n    always {\n        out_data = in_pkt.data\n    }\n}\n";
    let mut workspace = Workspace::new();
    add_lucid(&mut workspace, "globals.luc", globals);
    let top_file = add_lucid(&mut workspace, "top.luc", top);
    let hover = workspace
        .hover(top_file, at(top, "in_pkt.data") + TextSize::from(7))
        .expect("hover on struct member");

    let lsp_hover = to_lsp_hover(&LineIndex::new(top), &hover);
    match lsp_hover.contents {
        HoverContents::Markup(markup) => {
            assert_eq!(markup.kind, MarkupKind::Markdown);
            assert!(markup.value.contains("struct Types.packet"));
            assert!(markup.value.contains("data[8]"));
            assert!(!markup.value.contains("Width:"));
        }
        other => panic!("expected markdown hover, got {other:?}"),
    }
}
