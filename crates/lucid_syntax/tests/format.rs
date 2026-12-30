use std::{
    fs,
    path::{Path, PathBuf},
};

use lucid_syntax::{SyntaxKind, format::format, lex, parse};

fn luc_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(luc_files(&path));
        } else if path.extension().is_some_and(|extension| extension == "luc") {
            files.push(path);
        }
    }
    files.sort();
    files
}

fn tokens_without_trivia(text: &str) -> Vec<(SyntaxKind, String)> {
    let tokens = lex(text);
    let mut offsets = Vec::with_capacity(tokens.len());
    let mut offset = 0;
    for token in &tokens {
        let end = offset + u32::from(token.len) as usize;
        offsets.push((offset, end));
        offset = end;
    }
    tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            if token.kind.is_trivia() {
                return None;
            }
            if token.kind == SyntaxKind::SEMICOLON && semicolon_at_newline(&tokens, index) {
                return None;
            }
            let (start, end) = offsets[index];
            let spelling = if token.kind == SyntaxKind::NEWLINE {
                "\n".to_owned()
            } else {
                text[start..end].to_owned()
            };
            Some((token.kind, spelling))
        })
        .collect()
}

fn semicolon_at_newline(tokens: &[lucid_syntax::Token], index: usize) -> bool {
    let previous = (0..index)
        .rev()
        .find(|&at| !tokens[at].kind.is_trivia())
        .map(|at| tokens[at].kind);
    let next = (index + 1..tokens.len())
        .find(|&at| !tokens[at].kind.is_trivia())
        .map(|at| tokens[at].kind);
    previous == Some(SyntaxKind::NEWLINE) || next == Some(SyntaxKind::NEWLINE)
}

#[test]
fn formats_nested_block_indentation() {
    let input = "module m(){\nalways{\nif(a){\na = 1\n}\n}\n}\n";
    let formatted = format(input);

    assert_eq!(
        formatted,
        "module m(){\n    always{\n        if(a){\n            a = 1\n        }\n    }\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn formats_binary_and_ternary_operator_spacing() {
    let input = "module m(){\nsig a=1+2\nsig ternary=a?1:2\n}\n";
    let formatted = format(input);

    assert_eq!(
        formatted,
        "module m(){\n    sig a = 1 + 2\n    sig ternary = a ? 1 : 2\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn formats_prefix_and_comma_spacing() {
    let input = "module m(){\nsig array={1,2}\nsig invert=~ a\n}\n";
    let formatted = format(input);

    assert_eq!(
        formatted,
        "module m(){\n    sig array = {1, 2}\n    sig invert = ~a\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn formats_multiline_param_port_and_connection_lists() {
    let input = "module child #(\nA = 1,\nB = 2,\n) (\ninput a,\noutput b,\n) {\n}\nmodule top () {\nsig a\nsig b\nchild u (\n.a(a),\n.b(b),\n)\n}\n";
    assert!(parse(input).errors().is_empty());

    let formatted = format(input);
    assert_eq!(
        formatted,
        "module child #(\n    A = 1,\n    B = 2,\n) (\n    input a,\n    output b,\n) {\n}\nmodule top () {\n    sig a\n    sig b\n    child u (\n        .a(a),\n        .b(b),\n    )\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn formats_single_statement_if_and_else_if_blocks() {
    let input = "module top () {\nsig a\nsig b\nalways{\nif(a)\nb=a\nelse if(a)\nb=a\n}\n}\n";
    assert!(parse(input).errors().is_empty());

    let formatted = format(input);
    assert_eq!(
        formatted,
        "module top () {\n    sig a\n    sig b\n    always{\n        if(a)\n            b = a\n        else if(a)\n            b = a\n    }\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn formats_case_arms_and_colon_spacing() {
    let input = "module top () {\nsig a\nsig b\nalways{\ncase(a){\n0:b=a\ndefault:b=a\n}\n}\n}\n";
    assert!(parse(input).errors().is_empty());

    let formatted = format(input);
    assert_eq!(
        formatted,
        "module top () {\n    sig a\n    sig b\n    always{\n        case(a){\n            0: b = a\n            default: b = a\n        }\n    }\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn removes_newline_adjacent_semicolons_and_normalizes_line_endings() {
    let formatted = format("module m () {\r\nsig a = 1;\r\n}\r\n");

    assert_eq!(formatted, "module m () {\n    sig a = 1\n}\n");
}

#[test]
fn preserves_same_line_semicolon_and_strips_semicolon_after_newline() {
    let input = "module m () {\nsig a = 1; sig b = 2\n;\n}\n";
    assert!(parse(input).errors().is_empty());

    let formatted = format(input);
    assert_eq!(formatted, "module m () {\n    sig a = 1; sig b = 2\n\n}\n");
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn preserves_multiline_block_comments_with_crlf_and_internal_indentation() {
    let input = "module m () {\r\n/*\r\n   kept\r\n     indent\r\n*/\r\nsig a = 1\r\n}\r\n";
    assert!(parse(input).errors().is_empty());

    let formatted = format(input);
    assert_eq!(
        formatted,
        "module m () {\n/*\n   kept\n     indent\n*/\n    sig a = 1\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn indents_if_on_new_line_after_else() {
    let input = "module m () {\nsig a\nsig b\nalways {\nif (a)\nb = 1\nelse\nif (a)\nb = 0\n}\n}\n";
    assert!(parse(input).errors().is_empty());

    let formatted = format(input);
    assert_eq!(
        formatted,
        "module m () {\n    sig a\n    sig b\n    always {\n        if (a)\n            b = 1\n        else\n            if (a)\n                b = 0\n    }\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn handles_trailing_commas_unary_after_binary_minus_and_colon_spacing() {
    let input = "module m #(P = 1 : P > 0,) (input a[8],) {\nsig x = a - - b\nsig s = a[3:0]\nsig arr = {1, 2,}\nsig c = c{1, 2,}\n}\n";
    assert!(parse(input).errors().is_empty());

    let formatted = format(input);
    assert_eq!(
        formatted,
        "module m #(P = 1: P > 0,) (input a[8],) {\n    sig x = a - -b\n    sig s = a[3: 0]\n    sig arr = {1, 2,}\n    sig c = c{1, 2,}\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn indents_global_assign_block_enum_struct_repeat_and_builders() {
    let input = "global G {\nconst A = 1\nenum E {\nONE,\nTWO\n}\nstruct s {\na[4],\nb[4]\n}\n}\nmodule m () {\n.clk(clk) {\ndff q\n}\nconst SC = <s>(\n.a(1),\n.b(2)\n)\nconst CC = c{\n1,\n2\n}\nconst AR = {\n1,\n2\n}\nconst DP = 2x{\n1\n}\nalways {\nrepeat(\ni,\n4\n) {\nq.d = i\n}\n}\n}\n";
    assert!(parse(input).errors().is_empty());

    let formatted = format(input);
    assert_eq!(
        formatted,
        "global G {\n    const A = 1\n    enum E {\n        ONE,\n        TWO\n    }\n    struct s {\n        a[4],\n        b[4]\n    }\n}\nmodule m () {\n    .clk(clk) {\n        dff q\n    }\n    const SC = <s>(\n        .a(1),\n        .b(2)\n    )\n    const CC = c{\n        1,\n        2\n    }\n    const AR = {\n        1,\n        2\n    }\n    const DP = 2x{\n        1\n    }\n    always {\n        repeat(\n            i,\n            4\n        ) {\n            q.d = i\n        }\n    }\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn handles_empty_input_and_input_without_trailing_newline() {
    assert_eq!(format(""), "");
    assert_eq!(
        format("module m(){\nsig a=1\n}"),
        "module m(){\n    sig a = 1\n}"
    );
}

#[test]
fn leaves_comments_and_string_literals_intact() {
    let input = "module m () {\n//  leave   this  \nsig value = \"a  + b\" //  trailing  \n}\n";
    let formatted = format(input);

    assert!(formatted.contains("//  leave   this  \n"), "{formatted}");
    assert!(formatted.contains("\"a  + b\""), "{formatted}");
    assert!(formatted.contains("//  trailing  \n"), "{formatted}");
}

#[test]
fn returns_malformed_source_unchanged() {
    let input = "module m {\n  sig value =\n";

    assert!(!parse(input).errors().is_empty());
    assert_eq!(format(input), input);
}

#[test]
fn corpus_formatting_is_idempotent_and_preserves_non_trivia_tokens() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = luc_files(&manifest.join("../alchitry_library/library"));
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .min(files.len().max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let files = &files;
            let next = &next;
            scope.spawn(move || {
                loop {
                    let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(file) = files.get(idx) else {
                        break;
                    };
                    let input = fs::read_to_string(file).unwrap();
                    let formatted = format(&input);
                    assert_eq!(
                        tokens_without_trivia(&formatted),
                        tokens_without_trivia(&input),
                        "{}",
                        file.display()
                    );
                    assert_eq!(
                        format(&formatted),
                        formatted,
                        "formatter is not idempotent for {}",
                        file.display()
                    );
                }
            });
        }
    });
}

#[test]
fn preserves_nested_reduction_operators_and_comma_before_prefix_ops() {
    let input = "module m (input a[4], input b[4], output o) {\n    const X = $pow(2, -3)\n    sig c[8] = c{a, -b}\n    always {\n        o = | |a & &b\n    }\n}\n";
    let formatted = format(input);
    assert!(parse(&formatted).errors().is_empty(), "{formatted}");
    assert!(formatted.contains("o = | |a & &b"), "{formatted}");
    assert!(formatted.contains("$pow(2, -3)"), "{formatted}");
    assert!(formatted.contains("c{a, -b}"), "{formatted}");
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn parses_builder_case_labels_and_testbench_with_builders() {
    let case_source = "module m (input a[4], output o) {\n    always {\n        case (a) {\n            4x{1b0}: o = 0\n            4x{1b1}: o = 1\n            c{2b10, 2b01}: o = 1\n            default: o = 0\n        }\n    }\n}\n";
    assert!(
        parse(case_source).errors().is_empty(),
        "{:?}",
        parse(case_source).errors()
    );

    let tb_source = "testbench tb { sig x = c{1b0, 1b1} }\nmodule top () {}\n";
    let parsed = parse(tb_source);
    assert_eq!(parsed.errors().len(), 1, "{:?}", parsed.errors());
}
