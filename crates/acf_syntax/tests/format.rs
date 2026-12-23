use std::{fs, path::Path};

use acf_syntax::format::format;

#[test]
fn formats_attribute_blocks_crlf_and_trailing_semicolons() {
    let source = "SIDE(TOP){\r\n pin clk A1;\r\n}\r\n";
    assert_eq!(format(source), "SIDE(TOP){\n    pin clk A1\n}\n");
}

#[test]
fn formatter_is_idempotent() {
    let source = "SIDE(TOP){\r\n pin clk A1;\r\n}\r\n";
    let formatted = format(source);
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn formatter_returns_invalid_input_unchanged() {
    let invalid = "pin clk\n";
    assert_eq!(format(invalid), invalid);
}

#[test]
fn empty_and_whitespace_only_inputs_produce_empty_output() {
    assert_eq!(format(""), "");
    assert_eq!(format("   \t \r\n\n  "), "");
}

#[test]
fn preserves_same_line_semicolon_and_strips_semicolon_before_newline_or_eof() {
    assert_eq!(format("pin a A1; pin b B1;\n"), "pin a A1; pin b B1\n");
    assert_eq!(format("pin a A1;"), "pin a A1\n");
}

#[test]
fn indents_nested_attribute_blocks_and_collapses_spaces_and_blank_lines() {
    let source =
        "SIDE(TOP)   {\n\n\nPULL(UP) {\n   pin   clk    A1   FREQUENCY(100MHz)\n\n}\n\n}\n";
    assert_eq!(
        format(source),
        "SIDE(TOP) {\n    PULL(UP) {\n        pin clk A1 FREQUENCY(100MHz)\n    }\n}\n"
    );
}

#[test]
fn normalizes_crlf_and_internal_newlines_in_native_block() {
    let source = "native {\r\n  set_property A B\r\n  set_property C D\r\n}\r\n";
    let formatted = format(source);
    assert_eq!(
        formatted,
        "native {\n  set_property A B\n  set_property C D\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn preserves_line_and_block_comments() {
    let source = "/* header */\nSIDE(TOP) {\n// note\n pin clk A1 // inline\n}\n";
    assert_eq!(
        format(source),
        "/* header */\nSIDE(TOP) {\n    // note\n    pin clk A1 // inline\n}\n"
    );
}

#[test]
fn corpus_formatting_is_idempotent() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../alchitry_library/library/components/Constraints");
    let mut files: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "acf"))
        .collect();
    files.sort();
    assert!(!files.is_empty());

    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        let formatted = format(&text);
        assert_eq!(
            format(&formatted),
            formatted,
            "formatter is not idempotent for {}",
            file.display()
        );
    }
}
#[test]
fn native_block_inside_attribute_block_preserves_following_indentation() {
    let input = "STANDARD(LVCMOS33) {\nnative {\nset_property FOO BAR\n}\npin led[0] B21\n}\n";
    let formatted = format(input);
    assert!(
        formatted.contains("    pin led[0] B21\n"),
        "expected pin to stay indented inside attribute block:\n{formatted}"
    );
    assert_eq!(format(&formatted), formatted);

    let single_line = "STANDARD(LVCMOS33) { pin clk N14 }\n";
    let parsed = acf_syntax::parse(single_line);
    assert!(
        parsed.errors().is_empty(),
        "closing brace should terminate pin cleanly: {:?}",
        parsed.errors()
    );
}
