use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use alchitry_boards::Board;
use alchitry_diagnostics::Severity;
use alchitry_library::{ComponentLibrary, TemplateLanguage, create_project, list_templates};
use alchitry_project::{
    NewFileKind, Workspace, add_project_components, create_project_file, rename_project_file,
    set_project_top, sync_project_ip_cores,
};

fn temp_dir(prefix: &str) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("alchitry-{prefix}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn all_systemverilog_templates_pass_workspace_checks_and_translate_for_every_board() {
    let templates: Vec<_> = list_templates()
        .expect("list templates")
        .into_iter()
        .filter(|template| template.language == TemplateLanguage::SystemVerilog)
        .collect();

    let expected_names = [
        "Base Project",
        "Button To LED",
        "Blinker Demo",
        "Hello World",
        "Register Interface Demo",
        "Io V2 Base",
        "Io V2 Demo",
    ];
    for expected in expected_names {
        assert!(
            templates.iter().any(|t| t.name == expected),
            "missing SystemVerilog starter template {expected:?}"
        );
    }

    let library = ComponentLibrary::default();
    let root = temp_dir("sv-templates-check");

    for template in &templates {
        for &board in &template.compatible_boards {
            let slug = format!(
                "{}_{}",
                template.name.replace(' ', "_"),
                board.name().replace([' ', '+'], "_")
            );
            let dest = root.join(&slug);
            let alp_path = create_project(&template.id, &slug, board, &dest).unwrap_or_else(|e| {
                panic!(
                    "failed to create SV template {} for {}: {e}",
                    template.id, board
                )
            });
            let alp_text = fs::read_to_string(&alp_path).expect("read .alp");

            let mut ws = Workspace::new();
            ws.set_lint_enabled(true);
            let loaded = ws.load_project(&alp_path, alp_text, &library);
            assert_eq!(
                loaded.top.as_deref(),
                Some("alchitry_top"),
                "template {} on {} should resolve top module alchitry_top",
                template.id,
                board
            );

            let diags = ws.diagnostics();
            let problems: Vec<_> = diags
                .iter()
                .filter(|d| matches!(d.severity, Severity::Error | Severity::Warning))
                .collect();
            assert!(
                problems.is_empty(),
                "template {} on {} reported errors/warnings:\n{:#?}",
                template.id,
                board,
                problems
            );

            let translation = ws.translate();
            let trans_errors: Vec<_> = translation
                .diagnostics
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .collect();
            assert!(
                trans_errors.is_empty(),
                "template {} on {} failed translation:\n{:#?}",
                template.id,
                board,
                trans_errors
            );
            assert!(
                !translation.files.is_empty(),
                "template {} on {} produced no translated/staged files",
                template.id,
                board
            );
            let hierarchy = ws.design_hierarchy_with_resolved_widths();
            assert_eq!(
                hierarchy.root.as_ref().map(|r| r.module_name.as_str()),
                Some("alchitry_top"),
                "template {} on {} failed SV hierarchy elaboration",
                template.id,
                board
            );
        }
    }

    let _ = fs::remove_dir_all(root);
}

#[test]
fn project_ops_support_sv_headers_rename_sv_stubs_and_set_top() {
    let root = temp_dir("sv-project-ops");
    let sv_base = list_templates()
        .unwrap()
        .into_iter()
        .find(|t| t.language == TemplateLanguage::SystemVerilog && t.name == "Base Project")
        .expect("SV Base Project template");
    let dest = root.join("demo");
    let alp_path = create_project(&sv_base.id, "demo", Board::AuV2T35, &dest).unwrap();

    // Create `.svh` and `.vh` header files and rename `.svh` <-> `.vh`.
    let svh_path = create_project_file(
        &alp_path,
        "source/defs.svh",
        NewFileKind::SystemVerilogHeader,
        "`define LED_WIDTH 8\n",
    )
    .expect("create .svh");
    assert!(svh_path.is_file());
    let vh_path =
        rename_project_file(&alp_path, &svh_path, "common_defs.vh").expect("rename .svh -> .vh");
    assert!(vh_path.is_file());
    assert_eq!(
        vh_path.file_name().and_then(|n| n.to_str()),
        Some("common_defs.vh")
    );
    let back_svh =
        rename_project_file(&alp_path, &vh_path, "common_defs.svh").expect("rename .vh -> .svh");
    assert!(back_svh.is_file());

    // `.svh` component paths are allowed in add_project_components.
    add_project_components(&alp_path, &["Defs/shared.svh".to_owned()])
        .expect("register .svh component");

    // `set_project_top` rejects headers, switches top by module name or relative path.
    assert!(set_project_top(&alp_path, "source/common_defs.svh").is_err());
    create_project_file(
        &alp_path,
        "source/alt_wrapper.sv",
        NewFileKind::SystemVerilog,
        "module custom_top (input logic clk, output logic led);\n  assign led = clk;\nendmodule\n",
    )
    .unwrap();
    let new_top = set_project_top(&alp_path, "custom_top").expect("set_project_top by module name");
    assert_eq!(new_top, "source/alt_wrapper.sv");

    let mut ws = Workspace::new();
    let loaded = ws.load_project(
        &alp_path,
        fs::read_to_string(&alp_path).unwrap(),
        &ComponentLibrary::default(),
    );
    assert_eq!(loaded.top.as_deref(), Some("custom_top"));

    // Switch back by relative path.
    let restored =
        set_project_top(&alp_path, "source/alchitry_top.sv").expect("set_project_top by path");
    assert_eq!(restored, "source/alchitry_top.sv");

    // `sync_project_ip_cores` detects `*_stub.sv` as well as `*_stub.v`.
    let core_dir = dest.join("cores").join("clk_wiz_sv");
    fs::create_dir_all(&core_dir).unwrap();
    fs::write(core_dir.join("clk_wiz_sv.xci"), "<xci/>").unwrap();
    fs::write(
        core_dir.join("clk_wiz_sv_stub.sv"),
        "module clk_wiz_sv(input logic clk_in1, output logic clk_out1); endmodule\n",
    )
    .unwrap();
    let scan = sync_project_ip_cores(&alp_path).expect("sync_project_ip_cores");
    assert_eq!(scan.found, vec!["clk_wiz_sv"]);
    assert!(
        scan.missing_stub.is_empty(),
        "expected *_stub.sv to be detected: {scan:?}"
    );

    let _ = fs::remove_dir_all(root);
}
