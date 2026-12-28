use acf_syntax::{
    SyntaxKind as K,
    ast::{AstNode, AttributeBlock, PortSegment},
    parse,
};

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
fn snapshot_ok_nested_attributes() {
    let ok = parse("PINOUT(V2) {\n pin clk CLK\n}\n");
    insta::assert_snapshot!("ok_nested_attributes", ok.debug_tree());
}

#[test]
fn snapshot_err_line_recovery() {
    let err = parse("pin data\npin reset A1\n");
    insta::assert_snapshot!("err_line_recovery", err.debug_tree());
}

#[test]
fn ast_accessors_expose_pin_range_attributes_and_attribute_blocks() {
    let text = "STANDARD(LVCMOS33), SIDE(TOP) {\n    pin clk A1 PULL(UP) DRIVE(8)\n}\n";
    let parsed = parse(text);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());

    let blocks: Vec<_> = parsed
        .syntax_node()
        .descendants()
        .filter_map(AttributeBlock::cast)
        .collect();
    assert_eq!(blocks.len(), 1);
    assert!(AttributeBlock::cast(parsed.syntax_node()).is_none());

    let pin = parsed.tree().pins().next().unwrap();
    let pin_range = pin.pin_range().unwrap();
    assert_eq!(
        &text[u32::from(pin_range.start()) as usize..u32::from(pin_range.end()) as usize],
        "A1"
    );
    let attr_names: Vec<_> = pin
        .attributes()
        .map(|attr| attr.name().unwrap().text().to_owned())
        .collect();
    assert_eq!(attr_names, vec!["PULL", "DRIVE"]);
}

#[test]
fn freq_unit_tokens_are_accepted_as_identifiers() {
    let text = "Hz(kHz) {\n    pin MHz GHz Hz(MHz)\n}\n";
    let parsed = parse(text);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());

    let pin = parsed.tree().pins().next().unwrap();
    assert_eq!(
        pin.port().unwrap().segments(),
        vec![PortSegment {
            name: "MHz".to_owned(),
            indices: Vec::new(),
        }]
    );
    assert_eq!(pin.pin().as_deref(), Some("GHz"));
    let attr = pin.attributes().next().unwrap();
    assert_eq!(attr.name().unwrap().text(), "Hz");
}

#[test]
fn parses_multi_dim_indices_and_recovers_on_malformed_index() {
    let ok = parse("pin bus[0][2].lane[3][4] A1\n");
    assert!(ok.errors().is_empty(), "{}", ok.debug_tree());
    assert_eq!(
        ok.tree().pins().next().unwrap().port().unwrap().segments(),
        vec![
            PortSegment {
                name: "bus".to_owned(),
                indices: vec![0, 2],
            },
            PortSegment {
                name: "lane".to_owned(),
                indices: vec![3, 4],
            },
        ]
    );

    let err = parse("pin bus[] A1\n");
    assert!(!err.errors().is_empty());
    assert_eq!(err.syntax_node().text().to_string(), "pin bus[] A1\n");
    assert_eq!(
        err.tree().pins().next().unwrap().port().unwrap().segments(),
        vec![PortSegment {
            name: "bus".to_owned(),
            indices: Vec::new(),
        }]
    );
}

#[test]
fn multi_attribute_block_header_parses_all_attributes() {
    let text = "STANDARD(LVCMOS33), SIDE(TOP) {\n    pin clk A1\n}\n";
    let parsed = parse(text);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    assert_eq!(
        parsed
            .syntax_node()
            .descendants()
            .filter(|node| node.kind() == K::ATTRIBUTE)
            .count(),
        2
    );
}

#[test]
fn rejects_non_attribute_block_headers_at_top_level() {
    for input in [
        "FOO(BAR) baz\n",
        "FOO(BAR\n) {}\n",
        "FOO(BAR\n",
        "FOO baz\n",
        "FOO(BAR), BAZ\n",
    ] {
        let parsed = parse(input);
        assert!(!parsed.errors().is_empty(), "expected error for {input:?}");
        assert!(
            parsed
                .syntax_node()
                .descendants()
                .all(|node| node.kind() != K::ATTRIBUTE_BLOCK),
            "should not parse as attribute block for {input:?}:\n{}",
            parsed.debug_tree()
        );
        assert_eq!(parsed.syntax_node().text().to_string(), input);
    }
}

#[test]
fn parses_real_frequency_bare_numbers_and_reports_missing_attribute_value() {
    let real_freq = parse("pin clk A1 FREQUENCY(33.33MHz)\n");
    assert!(real_freq.errors().is_empty(), "{}", real_freq.debug_tree());
    assert!(
        real_freq
            .syntax_node()
            .descendants()
            .any(|node| node.kind() == K::FREQUENCY)
    );

    let bare_numbers = parse("pin clk A1 DRIVE(8) SLEW(1.5)\n");
    assert!(
        bare_numbers.errors().is_empty(),
        "{}",
        bare_numbers.debug_tree()
    );
    assert!(
        bare_numbers
            .syntax_node()
            .descendants()
            .all(|node| node.kind() != K::FREQUENCY)
    );

    let missing_value = parse("pin clk A1 PULL()\n");
    assert!(
        missing_value
            .errors()
            .iter()
            .any(|error| error.message == "expected attribute value"),
        "{:?}",
        missing_value.errors()
    );
}

#[test]
fn parse_semi_handles_newline_then_semi_eof_and_trailing_junk() {
    let newline_then_semi = parse("pin clk A1\n;\npin rst B1\n");
    assert!(
        newline_then_semi.errors().is_empty(),
        "{}",
        newline_then_semi.debug_tree()
    );
    assert_eq!(newline_then_semi.tree().pins().count(), 2);

    let eof_no_newline = parse("pin clk A1");
    assert!(
        eof_no_newline.errors().is_empty(),
        "{}",
        eof_no_newline.debug_tree()
    );

    let trailing_junk = parse("pin clk A1 extra junk\npin rst B1\n");
    assert!(!trailing_junk.errors().is_empty());
    assert_eq!(trailing_junk.tree().pins().count(), 2);
    assert_eq!(
        trailing_junk.tree().pins().last().unwrap().pin().as_deref(),
        Some("B1")
    );
}

#[test]
fn error_recovery_inside_attribute_block_preserves_closing_brace() {
    let text = "SIDE(TOP) {\n    garbage tokens\n    pin clk A1\n}\npin rst B1\n";
    let parsed = parse(text);
    assert!(!parsed.errors().is_empty());
    assert_eq!(parsed.syntax_node().text().to_string(), text);
    assert_eq!(
        parsed
            .syntax_node()
            .descendants()
            .filter_map(AttributeBlock::cast)
            .count(),
        1
    );
    assert_eq!(parsed.tree().pins().count(), 2);

    let same_line_brace = parse("SIDE(TOP) { garbage }");
    assert!(!same_line_brace.errors().is_empty());
    assert_eq!(
        same_line_brace
            .syntax_node()
            .descendants()
            .filter_map(AttributeBlock::cast)
            .count(),
        1
    );
}

#[test]
fn reports_missing_member_missing_port_missing_pin_and_unterminated_native() {
    let missing_member = parse("pin a.\n");
    assert!(
        missing_member
            .errors()
            .iter()
            .any(|error| error.message == "expected port member name"),
        "{:?}",
        missing_member.errors()
    );

    let missing_port = parse("pin 123 B1\n");
    assert!(
        missing_port
            .errors()
            .iter()
            .any(|error| error.message == "expected port name"),
        "{:?}",
        missing_port.errors()
    );

    let missing_pin = parse("pin clk\n");
    assert!(
        missing_pin
            .errors()
            .iter()
            .any(|error| error.message == "expected pin name"),
        "{:?}",
        missing_pin.errors()
    );

    let unterminated_native = parse("native { a { b }");
    assert!(!unterminated_native.errors().is_empty());
    assert_eq!(
        unterminated_native.syntax_node().text().to_string(),
        "native { a { b }"
    );
}

#[test]
fn parses_untimed_io_delays_and_clock_groups() {
    let source = "\
UNTIMED {
    pin rst_n RESET
    pin led[0] LED0
}
STANDARD(LVCMOS33), INPUT_DELAY(ft_clk, min=3.3ns, max=7.2ns), OUTPUT_DELAY(ft_clk, min=-4.5ns, max=1.5ns) {
    pin ft_data[0] A2
}
pin btn A3 UNTIMED
pin rx A5 INPUT_DELAY(clk, 2.5ns, edge=fall)
clock_group async { clk, ft_clk, (pclk, pclk5x) }
clock_group exclusive { clk_a, clk_b }
";
    let parsed = parse(source);
    assert!(parsed.errors().is_empty(), "{:?}", parsed.errors());
    assert_eq!(parsed.syntax_node().text().to_string(), source);

    let tree = parsed.tree();
    assert_eq!(tree.pins().count(), 5);
    let groups: Vec<_> = tree.clock_groups().collect();
    assert_eq!(groups.len(), 2);
    assert_eq!(
        groups[0]
            .kind_token()
            .map(|t| t.text().to_owned())
            .as_deref(),
        Some("async")
    );
    let first_items: Vec<Vec<String>> = groups[0]
        .items()
        .map(|item| item.clocks().into_iter().map(|(name, _)| name).collect())
        .collect();
    assert_eq!(
        first_items,
        vec![
            vec!["clk".to_owned()],
            vec!["ft_clk".to_owned()],
            vec!["pclk".to_owned(), "pclk5x".to_owned()],
        ]
    );
    assert_eq!(
        groups[1]
            .kind_token()
            .map(|t| t.text().to_owned())
            .as_deref(),
        Some("exclusive")
    );

    // Formatter should be idempotent on all new constructs.
    let formatted = acf_syntax::format::format(source);
    assert_eq!(acf_syntax::format::format(&formatted), formatted);
}
