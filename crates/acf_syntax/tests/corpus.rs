use std::{fs, path::Path};

use acf_syntax::parse;

fn corpus_files() -> Vec<std::path::PathBuf> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../alchitry_library/library/components/Constraints");
    let mut files: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "acf"))
        .collect();
    files.sort();
    files
}

#[test]
fn upstream_constraint_corpus_parses_without_errors_and_round_trips() {
    let files = corpus_files();
    assert_eq!(files.len(), 8, "upstream ACF corpus changed");
    let mut failures = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        let parsed = parse(&text);
        assert_eq!(
            parsed.syntax_node().text().to_string(),
            text,
            "{}",
            file.display()
        );
        if !parsed.errors().is_empty() {
            failures.push(format!("{}:\n{}", file.display(), parsed.debug_tree()));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn corpus_prefix_truncations_never_panic_or_lose_text() {
    for file in corpus_files().into_iter().take(3) {
        let text = fs::read_to_string(&file).unwrap();
        for end in text
            .char_indices()
            .map(|(offset, _)| offset)
            .chain(std::iter::once(text.len()))
        {
            let prefix = &text[..end];
            assert_eq!(parse(prefix).syntax_node().text().to_string(), prefix);
        }
    }
}

#[test]
fn corpus_byte_mutations_never_panic_or_lose_text() {
    for file in corpus_files().into_iter().take(3) {
        let text = fs::read_to_string(&file).unwrap();
        let mut bytes = text.as_bytes().to_vec();
        if let Some(byte) = bytes.iter_mut().find(|byte| byte.is_ascii_alphanumeric()) {
            *byte = b'@';
        }
        let mutated = String::from_utf8(bytes).unwrap();
        assert_eq!(
            parse(&mutated).syntax_node().text().to_string(),
            mutated,
            "{}",
            file.display()
        );
    }
}
