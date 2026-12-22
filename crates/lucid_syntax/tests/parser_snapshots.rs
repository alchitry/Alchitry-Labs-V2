use std::fs;

use lucid_syntax::parse;

fn snapshot_directory(group: &str) {
    let directory = format!("{}/test_data/parser/{group}", env!("CARGO_MANIFEST_DIR"));
    let mut files: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "luc"))
        .collect();
    files.sort();

    for file in files {
        let input = fs::read_to_string(&file).unwrap().replace("\r\n", "\n");
        let parsed = parse(&input);
        assert_eq!(parsed.syntax_node().text().to_string(), input);
        if group == "ok" {
            assert!(
                parsed.errors().is_empty(),
                "{}: {:?}",
                file.display(),
                parsed.errors()
            );
        } else {
            let stem = file.file_stem().unwrap().to_string_lossy();
            if stem == "unsupported_test_fun" {
                assert_eq!(parsed.errors().len(), 2, "{}", file.display());
                assert!(parsed.errors().iter().all(|error| {
                    error
                        .message
                        .ends_with("are not supported; use a Python testbench")
                }));
            } else if stem.starts_with("unsupported_testbench")
                || stem.starts_with("testbench_no_body")
            {
                assert_eq!(parsed.errors().len(), 1, "{}", file.display());
                assert_eq!(
                    parsed.errors()[0].message,
                    "testbenches are not supported; use a Python testbench"
                );
            } else {
                assert!(!parsed.errors().is_empty(), "{}", file.display());
            }
        }
        let name = format!("{group}_{}", file.file_stem().unwrap().to_string_lossy());
        insta::assert_snapshot!(name, parsed.debug_tree());
    }
}

#[test]
fn valid_header_snapshots() {
    snapshot_directory("ok");
}

#[test]
fn unsupported_testbench_snapshot() {
    snapshot_directory("err");
}
