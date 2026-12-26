use std::{
    fs,
    path::{Path, PathBuf},
};

use lucid_syntax::parse;

fn luc_files(directory: &Path) -> Vec<PathBuf> {
    assert!(
        directory.is_dir(),
        "{} is not a directory",
        directory.display()
    );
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

fn corpus_directory(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("test_data")
        .join(name)
}

fn library_files() -> Vec<PathBuf> {
    let library = Path::new(env!("CARGO_MANIFEST_DIR")).join("../alchitry_library/library");
    luc_files(&library)
}

fn testbench_files() -> Vec<PathBuf> {
    let directory = corpus_directory("corpus_testbench");
    let files = luc_files(&directory);
    assert!(
        !files.is_empty(),
        "{} must contain at least one testbench corpus file",
        directory.display()
    );
    files
}

#[test]
fn vendored_non_testbench_corpus_parses_losslessly() {
    let files = library_files();
    assert_eq!(files.len(), 107, "vendored corpus file count changed");
    let mut failures = Vec::new();
    for file in files {
        let input = fs::read_to_string(&file).unwrap();
        let parsed = parse(&input);
        assert_eq!(
            parsed.syntax_node().text().to_string(),
            input,
            "{}",
            file.display()
        );
        if !parsed.errors().is_empty() {
            failures.push(format!("{}: {:?}", file.display(), parsed.errors()));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn testbench_corpus_has_only_targeted_errors_and_is_lossless() {
    for file in testbench_files() {
        let input = fs::read_to_string(&file).unwrap();
        let parsed = parse(&input);
        assert_eq!(
            parsed.syntax_node().text().to_string(),
            input,
            "{}",
            file.display()
        );
        assert!(
            !parsed.errors().is_empty(),
            "{} produced no errors",
            file.display()
        );
        assert!(
            parsed.errors().iter().all(|error| {
                error.message.contains("not supported")
                    && error.message.ends_with("use a Python testbench")
            }),
            "{}: {:?}",
            file.display(),
            parsed.errors()
        );
    }
}

#[test]
fn corpus_prefix_truncations_never_panic_or_lose_source() {
    let mut samples: Vec<_> = library_files()
        .into_iter()
        .map(|file| (fs::read_to_string(&file).unwrap(), file))
        .collect();
    samples.sort_by_key(|(text, _)| text.len());

    for (text, _) in samples.iter().take(3) {
        for end in text
            .char_indices()
            .map(|(offset, _)| offset)
            .chain(std::iter::once(text.len()))
        {
            let prefix = &text[..end];
            let parsed = parse(prefix);
            assert_eq!(parsed.syntax_node().text().to_string(), prefix);
        }
    }
}

#[test]
fn corpus_byte_mutations_never_panic_or_lose_source() {
    let mut samples: Vec<_> = library_files()
        .into_iter()
        .map(|file| (fs::read_to_string(&file).unwrap(), file))
        .collect();
    samples.sort_by_key(|(text, _)| text.len());

    let (text, _) = &samples[0];
    let mut offsets = vec![
        0,
        text.len() / 3,
        text.len() / 2,
        text.len().saturating_sub(1),
    ];
    offsets.sort_unstable();
    offsets.dedup();
    for offset in offsets {
        let Some(byte_index) = (offset..text.len())
            .chain((0..offset).rev())
            .find(|index| text.as_bytes()[*index].is_ascii())
        else {
            continue;
        };
        let mut bytes = text.as_bytes().to_vec();
        bytes[byte_index] = if bytes[byte_index] == b'@' {
            b'_'
        } else {
            b'@'
        };
        let mutated = String::from_utf8(bytes).unwrap();
        let parsed = parse(&mutated);
        assert_eq!(parsed.syntax_node().text().to_string(), mutated);
    }
}
