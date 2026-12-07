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
fn formats_indentation_and_expression_spacing() {
    let input = "module m(){\nsig a=1+2\nsig ternary=a?1:2\nsig array={1,2}\nsig invert=~ a\nalways{\nif(a){\na=1\n}\n}\n}\n";
    let formatted = format(input);

    assert_eq!(
        formatted,
        "module m(){\n    sig a = 1 + 2\n    sig ternary = a ? 1 : 2\n    sig array = {1, 2}\n    sig invert = ~a\n    always{\n        if(a){\n            a = 1\n        }\n    }\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn formats_multiline_lists_connections_case_and_single_statement_blocks() {
    let input = "module child #(\nA = 1,\nB = 2,\n) (\ninput a,\noutput b,\n) {\n}\nmodule top () {\nsig a\nsig b\nchild u (\n.a(a),\n.b(b),\n)\nalways{\nif(a)\nb=a\nelse if(a)\nb=a\ncase(a){\n0:b=a\ndefault:b=a\n}\n}\n}\n";
    assert!(parse(input).errors().is_empty());

    let formatted = format(input);
    assert_eq!(
        formatted,
        "module child #(\n    A = 1,\n    B = 2,\n) (\n    input a,\n    output b,\n) {\n}\nmodule top () {\n    sig a\n    sig b\n    child u (\n        .a(a),\n        .b(b),\n    )\n    always{\n        if(a)\n            b = a\n        else if(a)\n            b = a\n        case(a){\n            0: b = a\n            default: b = a\n        }\n    }\n}\n"
    );
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn removes_newline_adjacent_semicolons_and_normalizes_line_endings() {
    let formatted = format("module m () {\r\nsig a = 1;\r\n}\r\n");

    assert_eq!(formatted, "module m () {\n    sig a = 1\n}\n");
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
    let corpora = [manifest.join("../alchitry_library/library")];
    for file in corpora.iter().flat_map(|corpus| luc_files(corpus)) {
        let input = fs::read_to_string(&file).unwrap();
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
}
