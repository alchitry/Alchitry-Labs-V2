use std::fs;

use gpui_kit::{
    AppContext, Context, Entity, Focusable, TestAppContext, base::Root, component::ActiveTheme, px,
    size, test::TestWindowExt,
};

use crate::services::project::ProjectSession;

use super::support::{TestDirectory, open_project_for_ui_test, workspace};

#[gpui_kit::test]
fn ip_core_stubs_appear_under_ip_cores_and_editor_has_gutter_margin(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let project_dir = directory.0.join("ip_project");
    fs::create_dir_all(project_dir.join("source")).unwrap();
    fs::create_dir_all(project_dir.join("constraint")).unwrap();
    fs::create_dir_all(project_dir.join("ip")).unwrap();
    fs::write(
        project_dir.join("source/alchitry_top.luc"),
        "module alchitry_top (input clk, output led) {\n    clk_wiz_0 wiz (.clk_in1(clk), .clk_out1(led))\n}\n",
    )
    .unwrap();
    fs::write(project_dir.join("constraint/pins.acf"), "pin clk C11;\n").unwrap();
    fs::write(
        project_dir.join("ip/clk_wiz_0.luc"),
        "module clk_wiz_0 (input clk_in1, output clk_out1) {\n    always {\n        clk_out1 = clk_in1\n    }\n}\n",
    )
    .unwrap();
    fs::write(project_dir.join("ip/clk_wiz_0.xci"), "<ipxact:component/>").unwrap();
    let alp_path = project_dir.join("ip_project.alp");
    fs::write(
        &alp_path,
        r#"{
  "project": {
    "type": "V1.3",
    "projectName": "IP Tree Project",
    "board": "Alchitry Au",
    "sourceFiles": [
      { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true }
    ],
    "constraintFiles": [
      { "file": { "type": "DiskFile", "path": "constraint/pins.acf" } }
    ],
    "ipCores": [
      {
        "name": "clk_wiz_0",
        "stub": { "type": "DiskFile", "path": "ip/clk_wiz_0.luc" },
        "files": [ { "path": "ip/clk_wiz_0.xci" } ]
      }
    ]
  }
}"#,
    )
    .unwrap();

    let session_check = ProjectSession::open(&alp_path).unwrap();
    assert!(
        session_check
            .file_groups()
            .into_iter()
            .find(|group| group.name == "Sources")
            .is_some_and(|sources| {
                sources
                    .files
                    .iter()
                    .all(|file| !file.path.ends_with("clk_wiz_0.luc"))
            }),
        "IP core stub must not appear in Sources group"
    );

    let (window_handle, shell) = workspace(cx);
    let stub_id = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, alp_path, window, cx);
            });
            window.render_frame(cx);
            window.render_frame(cx);

            let stub_id = shell
                .read(cx)
                .shared
                .session
                .borrow()
                .as_ref()
                .unwrap()
                .info
                .ip_cores[0]
                .stub
                .expect("ip core stub id");

            let stub_el_id = format!("project-file-{}", stub_id.0);
            // IP cores start collapsed, so their stub files are hidden initially.
            assert!(
                window.try_find(stub_el_id.clone()).is_none(),
                "stub file should be hidden while the IP core entry is collapsed"
            );
            assert!(
                shell
                    .read(cx)
                    .project_panel
                    .read(cx)
                    .is_folder_collapsed("ip:0:clk_wiz_0"),
                "the IP-core branch should start collapsed"
            );
            assert!(
                !shell
                    .read(cx)
                    .project_panel
                    .read(cx)
                    .is_folder_collapsed("group:IpCores"),
                "the IP-core group should start expanded"
            );
            assert!(
                window.try_find("project-ip-core-ip:0:clk_wiz_0").is_some(),
                "the IP-core branch should be visible"
            );

            // Expanding mounts its stub immediately while the measured reveal animates.
            window.click_with_options(
                "project-ip-core-ip:0:clk_wiz_0",
                gpui_kit::test::ClickOptions::new().with_offset(gpui_kit::point(px(10.), px(15.))),
                cx,
            );
            window.render_frame(cx);
            assert!(
                !shell
                    .read(cx)
                    .project_panel
                    .read(cx)
                    .is_folder_collapsed("ip:0:clk_wiz_0"),
                "the IP-core row click should expand its tree state"
            );
            assert!(
                window.try_find(stub_el_id).is_some(),
                "stub row should mount when its IP core expands"
            );
            stub_id
        })
        .unwrap();

    let stub_el_id = format!("project-file-{}", stub_id.0);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        let constraints_top = window
            .find("project-folder-group:Constraints")
            .bounds()
            .top();
        let ip_group_top = window.find("project-folder-group:IpCores").bounds().top();
        let ip_entry_top = window.find("project-ip-core-ip:0:clk_wiz_0").bounds().top();
        let stub_top = window.find(stub_el_id.clone()).bounds().top();
        assert!(
            ip_group_top > constraints_top && ip_entry_top > ip_group_top && stub_top > ip_entry_top,
            "expected stub row under IP Cores entry: constraints={constraints_top:?}, ip_group={ip_group_top:?}, ip_entry={ip_entry_top:?}, stub={stub_top:?}"
        );
        window.click_with_options(
            "project-ip-core-ip:0:clk_wiz_0",
            gpui_kit::test::ClickOptions::new().with_offset(gpui_kit::point(px(10.), px(15.))),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window.try_find(stub_el_id.clone()).is_some(),
            "stub should remain mounted during collapse"
        );
        let panel = shell.read(cx).project_panel.read(cx);
        let branch_collapsed = panel.is_folder_collapsed("ip:0:clk_wiz_0");
        let group_collapsed = panel.is_folder_collapsed("group:IpCores");
        let branch_bounds = window.find("project-ip-core-ip:0:clk_wiz_0").bounds();
        let group_bounds = window.find("project-folder-group:IpCores").bounds();
        let reveal_bounds = window.find("tree-reveal-group:IpCores").bounds();
        let content_bounds = window.find("tree-content-group:IpCores").bounds();
        let project_bounds = window.find("project-region").bounds();
        assert!(
            branch_collapsed && !group_collapsed,
            "expected only the IP-core branch to collapse: branch={branch_collapsed}, group={group_collapsed}, branch_bounds={branch_bounds:?}, group_bounds={group_bounds:?}, reveal_bounds={reveal_bounds:?}, content_bounds={content_bounds:?}, project_bounds={project_bounds:?}"
        );
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        assert!(window.try_find(stub_el_id.clone()).is_none());
        assert!(
            !shell
                .read(cx)
                .project_panel
                .read(cx)
                .is_folder_collapsed("group:IpCores"),
            "the IP-core group should remain expanded after its child settles"
        );
        window.click_with_options(
            "project-ip-core-ip:0:clk_wiz_0",
            gpui_kit::test::ClickOptions::new().with_offset(gpui_kit::point(px(10.), px(15.))),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    let editor = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
            window.click_with_options(
                stub_el_id,
                gpui_kit::test::ClickOptions::new().with_offset(gpui_kit::point(px(30.), px(15.))),
                cx,
            );
            let active = *shell.read(cx).shared.active_file.borrow();
            assert_eq!(active, Some(stub_id));
            shell.read(cx).editor_panels[0]
                .panel
                .read(cx)
                .editor
                .clone()
        })
        .unwrap();

    // Verify code editor gutter gap adds extra left margin compared to default GutterStyle (6px).
    let actual_offset = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let state = editor.read(cx);
            let char_bounds = state.range_to_bounds(&(0..1)).unwrap();
            char_bounds.left() - state.input_bounds().left()
        })
        .unwrap();

    struct DefaultGutterProbe(Entity<gpui_kit::component::input::EditorState>);
    impl gpui_kit::Render for DefaultGutterProbe {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            cx: &mut Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            use gpui_kit::{ParentElement as _, Styled as _};
            gpui_kit::div()
                .size_full()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(cx.theme().mono_font_size)
                .child(gpui_kit::component::input::Editor::new(&self.0).size_full())
        }
    }

    let mut default_state = None;
    let probe_window = cx.open_window(size(px(800.), px(600.)), |window, cx| {
        let state = cx.new(|cx| {
            let mut state = gpui_kit::component::input::EditorState::new(window, cx)
                .line_number(true)
                .folding(true)
                .indent_guides(false)
                .default_value("module x() {}\n");
            state.create_gutter_decorations_collection(Vec::new(), cx);
            state
        });
        default_state = Some(state.clone());
        let view = cx.new(|_| DefaultGutterProbe(state));
        Root::new(view, window, cx)
    });
    let default_state = default_state.unwrap();
    let default_offset = cx
        .update_window(probe_window.into(), |_, window, cx| {
            window.render_frame(cx);
            let state = default_state.read(cx);
            let char_bounds = state.range_to_bounds(&(0..1)).unwrap();
            char_bounds.left() - state.input_bounds().left()
        })
        .unwrap();

    let delta = actual_offset - default_offset;
    assert!(
        (delta - px(5.)).abs() <= px(0.5),
        "expected ~5px extra gutter margin (11px vs 6px default), got delta={delta:?} (actual={actual_offset:?}, default={default_offset:?}, stub={stub_id:?})"
    );
}

#[gpui_kit::test]
fn broken_ip_core_can_be_synced_or_deleted_to_clear_errors(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let project_dir = directory.0.join("Hello RAM Test");
    fs::create_dir_all(project_dir.join("source")).unwrap();
    fs::create_dir_all(project_dir.join("constraint")).unwrap();
    fs::create_dir_all(project_dir.join("cores/mig_7series_0")).unwrap();
    fs::write(
        project_dir.join("source/alchitry_top.luc"),
        "module alchitry_top (input clk, output led) {\n    always {\n        led = clk\n    }\n}\n",
    )
    .unwrap();
    fs::write(
        project_dir.join("constraint/pins.acf"),
        "pin clk C11;\npin led K13;\n",
    )
    .unwrap();
    fs::write(
        project_dir.join("cores/mig_7series_0/mig_7series_0.xci"),
        "<ipxact:component/>",
    )
    .unwrap();
    let alp_path = project_dir.join("Hello RAM Test.alp");
    fs::write(
        &alp_path,
        r#"{
  "project": {
    "type": "V1.3",
    "projectName": "Hello RAM Test",
    "board": "Alchitry Au V2 (35T)",
    "sourceFiles": [
      { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true }
    ],
    "constraintFiles": [
      { "file": { "type": "DiskFile", "path": "constraint/pins.acf" } }
    ],
    "ipCores": [
      {
        "name": "mig_7series_0",
        "stub": null,
        "files": [ { "type": "DiskFile", "path": "cores/mig_7series_0/mig_7series_0.xci" } ]
      }
    ]
  }
}"#,
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, alp_path.clone(), window, cx);
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let diagnostics = shell.read(cx).shared.diagnostics.borrow().clone();
        assert!(
            diagnostics.iter().any(|d| d.code == "P0010"),
            "expected missing stub diagnostic: {diagnostics:#?}"
        );
        assert!(
            diagnostics
                .iter()
                .all(|d| !d.message.contains("DiskFile is missing its path")),
            "null stub should not emit DiskFile missing path: {diagnostics:#?}"
        );
        assert!(
            window
                .try_find("project-ip-core-ip:0:mig_7series_0")
                .is_some(),
            "broken IP core without stub should still appear in the Project panel"
        );

        // If a stub appears on disk (e.g. regenerated), dispatching SyncIpCores on
        // ProjectPanel resolves the error without double-leasing ProjectPanel.
        fs::write(
            project_dir.join("cores/mig_7series_0/mig_7series_0_stub.v"),
            "module mig_7series_0(); endmodule\n",
        )
        .unwrap();
        let project_focus = shell.read(cx).project_panel.read(cx).focus_handle(cx);
        window.focus(&project_focus, cx);
        window.dispatch_action(Box::new(crate::panels::SyncIpCores), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let diagnostics_after_sync = shell.read(cx).shared.diagnostics.borrow().clone();
        assert!(
            diagnostics_after_sync.iter().all(|d| d.code != "P0010"),
            "syncing should register the stub and clear P0010: {diagnostics_after_sync:#?}"
        );

        // Deleting the IP core removes it from the project, tree, and disk.
        shell.update(cx, |shell, cx| {
            shell.delete_ip_core_now(
                alp_path.clone(),
                "mig_7series_0".to_owned(),
                None,
                window,
                cx,
            );
        });
        window.render_frame(cx);
        assert!(!project_dir.join("cores/mig_7series_0").exists());
        assert!(
            shell
                .read(cx)
                .shared
                .session
                .borrow()
                .as_ref()
                .unwrap()
                .info
                .ip_cores
                .is_empty()
        );
        assert!(
            window
                .try_find("project-ip-core-ip:0:mig_7series_0")
                .is_none()
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn ip_core_part_mismatch_is_error_on_xci_and_prompts_regeneration_when_not_regenerating(
    cx: &mut TestAppContext,
) {
    use alchitry_diagnostics::Severity;
    use gpui_kit::component::dock::PanelId;

    use crate::services::jobs::{JobEvent, JobHandle};

    let directory = TestDirectory::new();
    let project_dir = directory.0.join("ip_mismatch_project");
    fs::create_dir_all(project_dir.join("source")).unwrap();
    fs::create_dir_all(project_dir.join("cores/clk_wiz_0")).unwrap();
    fs::write(
        project_dir.join("source/alchitry_top.luc"),
        "module alchitry_top (input clk, output led) {\n    clk_wiz_0 wiz (.clk_in1(clk), .clk_out1(led))\n}\n",
    )
    .unwrap();
    fs::write(
        project_dir.join("cores/clk_wiz_0/clk_wiz_0_stub.v"),
        "module clk_wiz_0 (input clk_in1, output clk_out1); endmodule\n",
    )
    .unwrap();
    fs::write(
        project_dir.join("cores/clk_wiz_0/clk_wiz_0.xci"),
        r#"{"ip_inst":{"component_reference":"xilinx.com:ip:clk_wiz:6.0","parameters":{"project_parameters":{"PART":[{"value":"xc7a35tftg256-1"}]}}}}"#,
    )
    .unwrap();
    let alp_path = project_dir.join("ip_mismatch_project.alp");
    fs::write(
        &alp_path,
        r#"{
  "project": {
    "type": "V1.3",
    "projectName": "IP Mismatch Project",
    "board": "Alchitry Au V2 50T",
    "sourceFiles": [
      { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true }
    ],
    "constraintFiles": [],
    "ipCores": [
      {
        "name": "clk_wiz_0",
        "stub": { "type": "DiskFile", "path": "cores/clk_wiz_0/clk_wiz_0_stub.v" },
        "files": [ { "type": "DiskFile", "path": "cores/clk_wiz_0/clk_wiz_0.xci" } ]
      }
    ]
  }
}"#,
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    let (problem_index, xci_path) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                // Point Vivado at a nonexistent path so confirming regeneration
                // never spawns a real Vivado process during UI tests.
                let mut settings = shell.settings_store.settings().clone();
                settings.vivado_path = Some(directory.0.join("missing-vivado"));
                shell.settings_store =
                    crate::services::settings::SettingsStore::in_memory(settings);
                open_project_for_ui_test(shell, alp_path.clone(), window, cx);
                let summary_id = PanelId::from(shell.summary_panel.entity_id());
                shell.output_dock_area.update(cx, |area, cx| {
                    area.select_panel(summary_id, window, cx);
                });
            });
            window.render_frame(cx);
            window.render_frame(cx);

            let (xci_file, xci_path) = {
                let session = shell.read(cx).shared.session.borrow();
                let core = &session.as_ref().unwrap().info.ip_cores[0];
                (
                    core.xci_file.expect("xci file id"),
                    core.xci.clone().unwrap(),
                )
            };

            let problems = shell.read(cx).summary_panel.read(cx).problems();
            let (index, problem) = problems
                .iter()
                .enumerate()
                .find(|(_, problem)| problem.message.contains("targets FPGA part"))
                .expect("expected IP core part mismatch problem");
            assert_eq!(problem.severity, Severity::Error);
            assert_eq!(problem.file, xci_file);
            assert_eq!(problem.location, "cores/clk_wiz_0/clk_wiz_0.xci");
            assert_eq!(problem.regenerate_ip_core.as_deref(), Some("clk_wiz_0"));

            // Clicking the error opens an Alchitry confirmation dialog.
            window.click(("summary-problem", index), cx);
            (index, xci_path)
        })
        .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("clicking IP core mismatch error should open an Alchitry dialog");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert!(shell.read(cx).active_job.is_none());
    });

    // While the IP core is currently being regenerated, clicking the error must not open a dialog.
    let (job_tx, regen_job) = JobHandle::for_test_regenerating_ip(vec![xci_path]);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.launch_job(regen_job, "Regenerating IP core clk_wiz_0", window, cx);
        });
        window.render_frame(cx);
        window.click(("summary-problem", problem_index), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert!(!shell.read(cx).dialog_window_pending);
        assert_eq!(
            shell.read(cx).shared.status.borrow().as_str(),
            "Regenerating IP core clk_wiz_0"
        );
    });

    // Finish the in-progress regeneration job.
    let _ = job_tx.send_blocking(JobEvent::Cancelled);
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(shell.read(cx).active_job.is_none());
    });

    // Clicking the error again opens the dialog, and confirming launches regeneration.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click(("summary-problem", problem_index), cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("dialog should open again once regeneration finishes");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        let status = shell.read(cx).shared.status.borrow().clone();
        assert!(
            status.contains("Regenerating IP core clk_wiz_0")
                || status.contains("missing-vivado")
                || status.contains("Vivado"),
            "expected regeneration job to start after confirming, got status: {status}"
        );
    });
}

#[gpui_kit::test]
fn board_change_and_ip_core_deletion_use_alchitry_confirmation_dialogs(cx: &mut TestAppContext) {
    use alchitry_boards::Board;
    use alchitry_project::set_project_board;

    let (directory, alp_path) = super::support::project();
    set_project_board(&alp_path, Board::Au).unwrap();
    let project_dir = alp_path.parent().unwrap();
    fs::create_dir_all(project_dir.join("cores/clk_wiz_0")).unwrap();
    fs::write(
        project_dir.join("cores/clk_wiz_0/clk_wiz_0_stub.v"),
        "module clk_wiz_0(input clk_in1, output clk_out1); endmodule\n",
    )
    .unwrap();
    fs::write(
        project_dir.join("cores/clk_wiz_0/clk_wiz_0.xci"),
        r#"{"ip_inst":{"project_parameters":{"PART":[{"value":"xc7a35tftg256-1"}]}}}"#,
    )
    .unwrap();
    let mut alp: serde_json::Value = serde_json::from_slice(&fs::read(&alp_path).unwrap()).unwrap();
    alp["project"]["ipCores"] = serde_json::json!([
        {
            "name": "clk_wiz_0",
            "stub": { "type": "DiskFile", "path": "cores/clk_wiz_0/clk_wiz_0_stub.v" },
            "files": [
                { "type": "DiskFile", "path": "cores/clk_wiz_0/clk_wiz_0.xci" }
            ]
        }
    ]);
    fs::write(&alp_path, serde_json::to_vec_pretty(&alp).unwrap()).unwrap();

    let settings_file = directory.0.join("gui_settings.json");
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            let settings = crate::services::settings::ToolSettings {
                vivado_path: Some(directory.0.join("missing-vivado")),
                ..Default::default()
            };
            shell.settings_store =
                crate::services::settings::SettingsStore::load_from(settings_file);
            let _ = shell.settings_store.update(settings);
            open_project_for_ui_test(shell, alp_path.clone(), window, cx);
        });
        window.render_frame(cx);
        window.click("status-bar-board-pill", cx);
        window.render_frame(cx);
        window.click("board-picker-option-au-v2-35t", cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Cancelling the board change confirmation keeps the current board.
    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("board change with IP cores should open an Alchitry confirmation dialog");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert_eq!(
            shell
                .read(cx)
                .shared
                .session
                .borrow()
                .as_ref()
                .and_then(|session| session.info.board),
            Some(Board::Au)
        );
    });

    // Confirming applies the new board.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("status-bar-board-pill", cx);
        window.render_frame(cx);
        window.click("board-picker-option-au-v2-35t", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("board change confirmation should re-open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert_eq!(
            shell
                .read(cx)
                .shared
                .session
                .borrow()
                .as_ref()
                .and_then(|session| session.info.board),
            Some(Board::AuV2T35)
        );
        // Clear any finished/failed regeneration job before testing IP core deletion.
        shell.update(cx, |shell, _| {
            shell.active_job = None;
        });
    });

    // Requesting IP core deletion opens an Alchitry confirmation dialog; cancel preserves it.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.request_delete_ip_core("clk_wiz_0".to_owned(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("IP core deletion should open an Alchitry confirmation dialog");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(project_dir.join("cores/clk_wiz_0").exists());

    // Confirming deletes the IP core from disk and the project.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.request_delete_ip_core("clk_wiz_0".to_owned(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("IP core deletion confirmation should re-open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(!project_dir.join("cores/clk_wiz_0").exists());
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert!(
            shell
                .read(cx)
                .shared
                .session
                .borrow()
                .as_ref()
                .unwrap()
                .info
                .ip_cores
                .is_empty()
        );
    });
}
