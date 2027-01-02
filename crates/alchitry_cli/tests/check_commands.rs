use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

static DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join("cli-check-tests")
            .join(format!("{name}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn alchitry(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_alchitry"))
        .args(args)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn write_alp(root: &Path, board: Option<&str>, source: &str) -> PathBuf {
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/top.luc"), source).unwrap();
    let alp = root.join("project.alp");
    let board_field = match board {
        Some(name) => format!(r#""board":"{name}","#),
        None => String::new(),
    };
    fs::write(
        &alp,
        format!(
            r#"{{"project":{{"type":"V1.3","projectName":"Check Test",{board_field}"sourceFiles":[{{"file":{{"type":"DiskFile","path":"src/top.luc"}},"top":true}}]}}}}"#
        ),
    )
    .unwrap();
    alp
}

#[test]
fn parse_command_handles_luc_acf_sv_tokens_and_syntax_errors() {
    let dir = TempDir::new("parse");

    let luc = dir.0.join("top.luc");
    fs::write(&luc, "module top (input clk) {\n    always {}\n}\n").unwrap();
    let out = alchitry(&["parse", luc.to_str().unwrap(), "--tokens"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("module"), "{text}");

    let bad_luc = dir.0.join("bad.luc");
    fs::write(&bad_luc, "module bad (\n").unwrap();
    let bad_out = alchitry(&["parse", bad_luc.to_str().unwrap()]);
    assert!(bad_out.status.success(), "{}", stderr(&bad_out));
    let bad_text = stdout(&bad_out);
    assert!(
        bad_text.contains(':'),
        "expected line:col error: {bad_text}"
    );

    let acf = dir.0.join("pins.acf");
    fs::write(&acf, "pin clk CLOCK;\n").unwrap();
    let acf_out = alchitry(&["parse", acf.to_str().unwrap(), "--tokens"]);
    assert!(acf_out.status.success(), "{}", stderr(&acf_out));
    assert!(stdout(&acf_out).contains("CLOCK"));

    let sv = dir.0.join("top.sv");
    fs::write(&sv, "module top(input logic clk); endmodule\n").unwrap();
    let sv_out = alchitry(&["parse", sv.to_str().unwrap(), "--tokens"]);
    assert!(sv_out.status.success(), "{}", stderr(&sv_out));
    let sv_text = stdout(&sv_out);
    assert!(sv_text.contains("MODULE_KW"), "{sv_text}");
    assert!(sv_text.contains("MODULE_DECL"), "{sv_text}");

    let svh = dir.0.join("defs.svh");
    fs::write(&svh, "`define WIDTH 8\n").unwrap();
    let svh_out = alchitry(&["parse", svh.to_str().unwrap(), "--tokens"]);
    assert!(svh_out.status.success(), "{}", stderr(&svh_out));
    let svh_text = stdout(&svh_out);
    assert!(svh_text.contains("SOURCE_FILE"), "{svh_text}");
    assert!(!svh_text.contains("ERROR"), "{svh_text}");

    let v = dir.0.join("legacy.v");
    fs::write(&v, "module legacy(input clk); endmodule\n").unwrap();
    let v_out = alchitry(&["parse", v.to_str().unwrap(), "--tokens"]);
    assert!(v_out.status.success(), "{}", stderr(&v_out));
    assert!(stdout(&v_out).contains("MODULE_KW"));

    let vh = dir.0.join("legacy.vh");
    fs::write(&vh, "`define LEGACY_W 4\n").unwrap();
    let vh_out = alchitry(&["parse", vh.to_str().unwrap(), "--tokens"]);
    assert!(vh_out.status.success(), "{}", stderr(&vh_out));
    assert!(stdout(&vh_out).contains("SOURCE_FILE"));
}

#[test]
fn check_command_handles_standalone_files_directory_walk_formats_and_no_lint() {
    let dir = TempDir::new("check-standalone");
    let clean = dir.0.join("clean.luc");
    fs::write(
        &clean,
        "module top (input a, output b) {\n    always {\n        b = a\n    }\n}\n",
    )
    .unwrap();

    let ok = alchitry(&["check", clean.to_str().unwrap(), "--top", "top"]);
    assert!(ok.status.success(), "{}", stderr(&ok));

    let dir_ok = alchitry(&["check", dir.0.to_str().unwrap(), "--top", "top"]);
    assert!(dir_ok.status.success(), "{}", stderr(&dir_ok));

    let err_file = dir.0.join("err.luc");
    fs::write(
        &err_file,
        "module bad (output b) {\n    always {\n        b = missing_sig\n    }\n}\n",
    )
    .unwrap();

    let short = alchitry(&["check", err_file.to_str().unwrap(), "--format", "short"]);
    assert_eq!(short.status.code(), Some(1));
    let short_out = stdout(&short);
    assert!(short_out.contains("missing_sig"), "{short_out}");

    let rich = alchitry(&["check", err_file.to_str().unwrap(), "--format", "rich"]);
    assert_eq!(rich.status.code(), Some(1));
    let rich_out = stdout(&rich);
    assert!(rich_out.contains("missing_sig"), "{rich_out}");
    assert_ne!(short_out, rich_out);

    // Lint warning with unused signal is suppressed by --no-lint.
    let warn_file = dir.0.join("warn.luc");
    fs::write(
        &warn_file,
        "module warn_mod (input a, output b) {\n    sig unused\n    always {\n        b = a\n    }\n}\n",
    )
    .unwrap();
    let with_lint = alchitry(&["check", warn_file.to_str().unwrap(), "--top", "warn_mod"]);
    assert!(with_lint.status.success(), "{}", stderr(&with_lint));
    let no_lint = alchitry(&[
        "check",
        warn_file.to_str().unwrap(),
        "--top",
        "warn_mod",
        "--no-lint",
    ]);
    assert!(no_lint.status.success(), "{}", stderr(&no_lint));
    assert!(stdout(&no_lint).len() <= stdout(&with_lint).len());
}

#[test]
fn check_command_handles_alp_overrides_and_rejects_alp_with_extra_paths() {
    let dir = TempDir::new("check-alp");
    let alp = write_alp(
        &dir.0,
        Some("Alchitry Au"),
        "module top (input a, output b) {\n    always {\n        b = a\n    }\n}\n",
    );

    let ok = alchitry(&[
        "check",
        alp.to_str().unwrap(),
        "--board",
        "Cu",
        "--top",
        "top",
    ]);
    assert!(ok.status.success(), "{}", stderr(&ok));

    let extra = dir.0.join("src/top.luc");
    let rejected = alchitry(&["check", alp.to_str().unwrap(), extra.to_str().unwrap()]);
    assert_eq!(rejected.status.code(), Some(2));
    assert!(stderr(&rejected).contains("either one .alp"));
}

#[test]
fn project_command_prints_metadata_and_sets_exit_status() {
    let ok_dir = TempDir::new("project-ok");
    let ok_alp = write_alp(
        &ok_dir.0,
        Some("Alchitry Au"),
        "module top (input a, output b) {\n    always {\n        b = a\n    }\n}\n",
    );
    let ok = alchitry(&["project", ok_alp.to_str().unwrap()]);
    assert!(ok.status.success(), "{}", stderr(&ok));
    let ok_out = stdout(&ok);
    assert!(ok_out.contains("Project: Check Test"), "{ok_out}");
    assert!(ok_out.contains("Board: Alchitry Au"), "{ok_out}");
    assert!(ok_out.contains("Top: top"), "{ok_out}");
    assert!(ok_out.contains("Files:"), "{ok_out}");
    assert!(ok_out.contains("IP cores:"), "{ok_out}");

    let err_dir = TempDir::new("project-err");
    let err_alp = write_alp(
        &err_dir.0,
        Some("Alchitry Au"),
        "module top (output b) {\n    always {\n        b = unknown_var\n    }\n}\n",
    );
    let err = alchitry(&["project", err_alp.to_str().unwrap()]);
    assert_eq!(err.status.code(), Some(1));
    assert!(stdout(&err).contains("unknown_var"));
}

#[test]
fn empty_args_unknown_subcommand_and_lsp_extra_arg_exit_2() {
    for args in [&[][..], &["not-a-command"], &["lsp", "--unexpected"]] {
        let out = alchitry(args);
        assert_eq!(out.status.code(), Some(2), "args={args:?}");
        assert!(stderr(&out).contains("usage: alchitry "), "args={args:?}");
    }
}

#[test]
fn load_command_validates_board_mode_and_missing_bitstream_without_hardware() {
    let dir = TempDir::new("load-validate");

    // 1. .alp project with no board selected.
    let no_board_alp = write_alp(&dir.0, None, "module top () {}\n");
    let no_board = alchitry(&["load", no_board_alp.to_str().unwrap()]);
    assert_eq!(no_board.status.code(), Some(2));
    assert!(
        stderr(&no_board).contains("no board selected"),
        "{}",
        stderr(&no_board)
    );

    // 2. --ram rejected for iCE40 board (Cu).
    let bin = dir.0.join("fake.bin");
    fs::write(&bin, [0u8; 4]).unwrap();
    let ram_cu = alchitry(&["load", bin.to_str().unwrap(), "--board", "Cu", "--ram"]);
    assert_eq!(ram_cu.status.code(), Some(2));
    assert!(
        stderr(&ram_cu).contains("not supported"),
        "{}",
        stderr(&ram_cu)
    );

    // 3. Missing .bin file rejected.
    let missing_bin = dir.0.join("missing.bin");
    let missing = alchitry(&["load", missing_bin.to_str().unwrap(), "--board", "Au"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(
        stderr(&missing).contains("bitstream not found"),
        "{}",
        stderr(&missing)
    );
}
