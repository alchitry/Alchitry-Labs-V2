use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use alchitry_toolchain::Platform;

fn temp_store(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("alchitry-cli-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

/// Writes the metadata of an install without any tools, which is all the store commands read.
fn fake_install(store: &Path, id: &str, date: &str) {
    let root = store.join(id);
    fs::create_dir_all(&root).unwrap();
    let metadata = serde_json::json!({
        "id": id,
        "root": root,
        "kind": "user",
        "release": {
            "id": format!("oss-cad-{date}"),
            "date": date,
            "platform": Platform::host().unwrap().key(),
            "url": "",
            "sha256": "",
            "size": 0
        },
        "profiles": ["sim"],
        "size_bytes": 1048576,
        "smoke": { "checks": [] },
        "installed_at": "0"
    });
    fs::write(root.join("toolchain.json"), metadata.to_string()).unwrap();
}

fn alchitry(store: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .args(["toolchain"])
        .args(args)
        .env("ALCHITRY_TOOLCHAIN_STORE", store)
        .env_remove("ALCHITRY_TOOLCHAIN")
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn use_switches_between_side_by_side_installs() {
    let store = temp_store("use");
    fake_install(&store, "oss-20261208-aaaaaaaa", "2026-12-08");
    fake_install(&store, "oss-20270115-aaaaaaaa", "2027-01-15");

    let output = alchitry(&store, &["use", "oss-20270115-aaaaaaaa"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let status = alchitry(&store, &["status", "--json"]);
    assert!(status.status.success(), "{}", stderr(&status));
    let report: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(report["active"], "oss-20270115-aaaaaaaa");
    let ids: Vec<_> = report["installs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|install| install["kind"] == "user")
        .map(|install| install["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, ["oss-20261208-aaaaaaaa", "oss-20270115-aaaaaaaa"]);

    let rollback = alchitry(&store, &["use", "oss-20261208-aaaaaaaa"]);
    assert!(rollback.status.success(), "{}", stderr(&rollback));
    let text = stdout(&alchitry(&store, &["status"]));
    assert!(text.contains("Active:   oss-20261208-aaaaaaaa"), "{text}");
    assert!(text.contains("* oss-20261208-aaaaaaaa"), "{text}");
    let _ = fs::remove_dir_all(store);
}

#[test]
fn remove_deletes_active_and_last_installs() {
    let store = temp_store("remove");
    fake_install(&store, "old", "2026-12-08");
    fake_install(&store, "new", "2027-01-15");
    assert!(alchitry(&store, &["use", "new"]).status.success());

    // Removing the active install falls back to the remaining install.
    let removed_active = alchitry(&store, &["remove", "new"]);
    assert!(
        removed_active.status.success(),
        "{}",
        stderr(&removed_active)
    );
    assert!(!store.join("new").exists());
    let status = alchitry(&store, &["status", "--json"]);
    assert!(status.status.success(), "{}", stderr(&status));
    let report: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(report["active"], "old");

    // Removing the last install succeeds cleanly.
    let removed_last = alchitry(&store, &["remove", "old"]);
    assert!(removed_last.status.success(), "{}", stderr(&removed_last));
    assert!(!store.join("old").exists());
    let _ = fs::remove_dir_all(store);
}

#[test]
fn use_missing_install_exits_with_error() {
    let store = temp_store("use-missing");
    let missing = alchitry(&store, &["use", "nonexistent"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(stderr(&missing).contains("not installed"));
    let _ = fs::remove_dir_all(store);
}

#[test]
fn status_json_on_empty_store_and_ty_status_succeed() {
    let store = temp_store("empty-status");
    let status = alchitry(&store, &["status", "--json"]);
    assert!(status.status.success(), "{}", stderr(&status));
    let report: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert!(report["platform"].as_str().is_some_and(|s| !s.is_empty()));
    let user_installs: Vec<_> = report["installs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|install| install["kind"] == "user")
        .collect();
    assert!(user_installs.is_empty());

    let ty = alchitry(&store, &["ty", "status"]);
    assert!(ty.status.success(), "{}", stderr(&ty));
    let ty_out = stdout(&ty);
    assert!(
        ty_out.contains("ty found at") || ty_out.contains("ty is not installed"),
        "{ty_out}"
    );
    let _ = fs::remove_dir_all(store);
}

#[test]
fn remove_missing_arg_or_unknown_id_exits_with_error() {
    let store = temp_store("remove-errors");
    let missing_arg = alchitry(&store, &["remove"]);
    assert_eq!(missing_arg.status.code(), Some(2));
    assert!(stderr(&missing_arg).contains("usage: alchitry toolchain"));

    let unknown = alchitry(&store, &["remove", "does-not-exist"]);
    assert_eq!(unknown.status.code(), Some(2));
    let _ = fs::remove_dir_all(store);
}

#[test]
fn malformed_toolchain_commands_print_usage() {
    let store = temp_store("usage");
    for args in [&["frobnicate"][..], &["use"], &["status", "--bogus"]] {
        let output = alchitry(&store, args);
        assert_eq!(output.status.code(), Some(2));
        assert!(stderr(&output).contains("usage: alchitry toolchain"));
    }
    let _ = fs::remove_dir_all(store);
}
