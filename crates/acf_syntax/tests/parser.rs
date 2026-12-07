use acf_syntax::{format::format, parse};

#[test]
fn nested_attribute_blocks_and_pin_paths_parse_losslessly() {
    let text =
        "SIDE(TOP) {\n    PULL(UP) {\n        pin data[1].byte[2] B3 FREQUENCY(100MHz)\n    }\n}\n";
    let parsed = parse(text);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    assert_eq!(parsed.syntax_node().text().to_string(), text);

    let pin = parsed.tree().pins().next().unwrap();
    let port = pin.port().unwrap();
    assert_eq!(
        port.segments(),
        vec![
            acf_syntax::ast::PortSegment {
                name: "data".to_owned(),
                indices: vec![1],
            },
            acf_syntax::ast::PortSegment {
                name: "byte".to_owned(),
                indices: vec![2],
            },
        ]
    );
    assert_eq!(pin.pin().as_deref(), Some("B3"));
}

#[test]
fn native_block_exposes_only_its_body_range() {
    let text = "native {\n  set_property x {nested}\n}\n";
    let parsed = parse(text);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    let native = parsed.tree().native_blocks().next().unwrap();
    let range = native.body_range().unwrap();
    assert_eq!(
        &text[u32::from(range.start()) as usize..u32::from(range.end()) as usize],
        "\n  set_property x {nested}\n"
    );
}

#[test]
fn bad_line_recovers_to_next_constraint_and_keeps_source() {
    let text = "pin data\npin reset A1\n";
    let parsed = parse(text);
    assert!(!parsed.errors().is_empty());
    assert_eq!(parsed.syntax_node().text().to_string(), text);
    assert_eq!(parsed.tree().pins().count(), 2);
    assert_eq!(
        parsed.tree().pins().last().unwrap().pin().as_deref(),
        Some("A1")
    );
}

#[test]
fn node_ranges_exclude_leading_trivia() {
    let text = "SIDE(TOP) {\n    /* c */ pin  data[1]   A1  FREQUENCY( 100MHz )\n}\n";
    let parsed = parse(text);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    for node in parsed.syntax_node().descendants().skip(1) {
        if let Some(token) = node.first_token() {
            assert!(
                !token.kind().is_trivia(),
                "{:?} at {:?} starts with trivia",
                node.kind(),
                node.text_range()
            );
        }
    }
}

#[test]
fn formatter_is_idempotent_and_refuses_invalid_input() {
    let source = "SIDE(TOP){\r\n pin clk A1;\r\n}\r\n";
    let formatted = format(source);
    assert_eq!(formatted, "SIDE(TOP){\n    pin clk A1\n}\n");
    assert_eq!(format(&formatted), formatted);
    let invalid = "pin clk\n";
    assert_eq!(format(invalid), invalid);
}

#[test]
fn parser_snapshots_cover_valid_and_recovery_trees() {
    let ok = parse("PINOUT(V2) {\n pin clk CLK\n}\n");
    insta::assert_snapshot!("ok_nested_attributes", ok.debug_tree());
    let err = parse("pin data\npin reset A1\n");
    insta::assert_snapshot!("err_line_recovery", err.debug_tree());
}
