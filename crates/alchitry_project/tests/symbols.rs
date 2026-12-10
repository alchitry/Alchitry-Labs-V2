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
