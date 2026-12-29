use std::fs;

use alchitry_boards::Board;
use alchitry_interface::LoadStage;
use alchitry_project::set_project_board;
use alchitry_toolchain::{
    GitStore, InstallKind, Installed, InstalledOpenXc7, OpenXc7Store, Platform, Profile, Release,
    SmokeReport, Store, TyStore, supported_profiles,
};
use gpui_kit::{AppContext, Entity, TestAppContext, WindowHandle, base::Root, test::TestWindowExt};

use crate::{
    services::{
        board_connections::BoardConnections,
        jobs::{JobEvent, JobHandle, LoadEvent, LoadFailureKind, LoadTarget},
        settings::SettingsStore,
        toolchain::Stores,
    },
    workspace::{WorkspaceShell, load_status::LoadUiState},
};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

fn launch_flash_load_with_build_log(
    cx: &mut TestAppContext,
) -> (
    TestDirectory,
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
    async_channel::Sender<JobEvent>,
) {
    let (directory, project_path) = project();
    set_project_board(&project_path, Board::AuV2T35).unwrap();
    let (window_handle, shell) = workspace(cx);
    let (tx, job) = JobHandle::for_test();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.job_output.borrow_mut() = vec![
                "[Vivado] write_bitstream completed".to_owned(),
                "Timing constraints met".to_owned(),
            ];
            shell.load_status = Some(LoadUiState::new_starting(
                Some(Board::AuV2T35),
                LoadTarget::Flash,
            ));
            shell.launch_load_job(job, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    (directory, window_handle, shell, tx)
}

fn send_flash_progress_events(tx: &async_channel::Sender<JobEvent>) {
    tx.send_blocking(JobEvent::Load(LoadEvent::Started {
        board: Some(Board::AuV2T35),
        target: LoadTarget::Flash,
        file_name: Some("alchitry_au_v2_35t.bit".to_owned()),
        total_bytes: Some(1024 * 1024),
    }))
    .unwrap();
    tx.send_blocking(JobEvent::Load(LoadEvent::Stage(LoadStage::ReadingFlashId)))
        .unwrap();
    tx.send_blocking(JobEvent::Load(LoadEvent::FlashId(0x00EF_4016)))
        .unwrap();
    tx.send_blocking(JobEvent::Load(LoadEvent::LogLine(
        "Flash ID: 0x00EF4016".to_owned(),
    )))
    .unwrap();
    tx.send_blocking(JobEvent::Load(LoadEvent::Stage(
        LoadStage::ProgrammingFlash {
            total_bytes: 1024 * 1024,
        },
    )))
    .unwrap();
    tx.send_blocking(JobEvent::Load(LoadEvent::Progress {
        current: 512 * 1024,
        total: 1024 * 1024,
    }))
    .unwrap();
}

#[gpui_kit::test]
fn load_progress_updates_pill_popover_and_preserves_build_log(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, tx) = launch_flash_load_with_build_log(cx);
    send_flash_progress_events(&tx);
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let status_bar = window.find("workspace-status-bar").bounds();
        let pill = window.find("status-bar-load-pill");
        assert!(pill.visible());
        assert!(pill.label().unwrap().contains("Program flash"));
        assert!(pill.label().unwrap().contains("50%"));
        assert!(pill.bounds().top() >= status_bar.top());
        assert!(pill.bounds().bottom() <= status_bar.bottom());

        // Popover automatically opens when the load starts.
        let popover = window.find("load-status-popover");
        assert!(popover.visible());
        assert!(popover.label().unwrap().contains("Loading to Flash"));
        let meta_line = window.find("load-popover-meta-line");
        assert!(
            meta_line.bounds().size.height <= window.line_height() * 1.5,
            "meta line wrapped onto multiple lines: {:?}",
            meta_line.bounds().size.height
        );
        let stats = window.find("load-popover-progress-stats");
        assert!(
            stats.bounds().right() <= popover.bounds().right(),
            "progress stats overshot popover right edge: {:?} > {:?}",
            stats.bounds().right(),
            popover.bounds().right()
        );

        // Completed Read flash ID stage displays the flash IDCODE instead of generic "Done".
        assert_eq!(
            window.find(("load-stage-row", 3usize)).label(),
            Some("Read flash ID: W25Q32JV (0xEF4016)")
        );

        // Existing build log lines remain completely untouched.
        let output = shell.read(cx).shared.job_output.borrow().clone();
        assert_eq!(
            output,
            vec![
                "[Vivado] write_bitstream completed".to_owned(),
                "Timing constraints met".to_owned(),
            ]
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn load_completion_collapses_popover_and_preserves_flash_id(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, tx) = launch_flash_load_with_build_log(cx);
    send_flash_progress_events(&tx);
    tx.send_blocking(JobEvent::Load(LoadEvent::Succeeded {
        message: "Loaded Alchitry Au V2 35T to flash.".to_owned(),
    }))
    .unwrap();
    tx.send_blocking(JobEvent::Finished {
        message: "Loaded Alchitry Au V2 35T to flash.".to_owned(),
        success: true,
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let pill = window.find("status-bar-load-pill");
        assert!(pill.label().unwrap().contains("Loaded to flash"));
        assert!(window.try_find("load-status-popover").is_none());

        // Re-opening the popover shows completion without Details or Serial Terminal buttons,
        // and preserves the read flash IDCODE on the Read flash ID step.
        window.click("status-bar-load-pill", cx);
        window.render_frame(cx);
        assert!(window.find("load-status-popover").visible());
        assert!(window.try_find("load-popover-details").is_none());
        assert!(window.try_find("load-popover-serial").is_none());
        assert_eq!(
            window.find(("load-stage-row", 3usize)).label(),
            Some("Read flash ID: W25Q32JV (0xEF4016)")
        );

        let output = shell.read(cx).shared.job_output.borrow().clone();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0], "[Vivado] write_bitstream completed");
    })
    .unwrap();
}

#[gpui_kit::test]
fn load_failure_opens_popover_without_clearing_build_log(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, fail_tx) = launch_flash_load_with_build_log(cx);
    fail_tx
        .send_blocking(JobEvent::Load(LoadEvent::Failed {
            kind: LoadFailureKind::MissingBitstream,
            title: "No bitstream built".to_owned(),
            summary: "Build the project first.".to_owned(),
            detail: None,
        }))
        .unwrap();
    fail_tx
        .send_blocking(JobEvent::Failed("Build the project first.".to_owned()))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("load-status-popover").visible());
        assert!(
            window
                .find("status-bar-load-pill")
                .label()
                .unwrap()
                .contains("Build required")
        );
        let output = shell.read(cx).shared.job_output.borrow().clone();
        assert_eq!(
            output,
            vec![
                "[Vivado] write_bitstream completed".to_owned(),
                "Timing constraints met".to_owned(),
            ]
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn load_popover_retry_and_flash_actions_disable_until_matching_board_connects(
    cx: &mut TestAppContext,
) {
    let (_directory, window_handle, _shell, fail_tx) = launch_flash_load_with_build_log(cx);
    fail_tx
        .send_blocking(JobEvent::Load(LoadEvent::Failed {
            kind: LoadFailureKind::NoBoard,
            title: "Board not detected".to_owned(),
            summary: "No Alchitry Au V2 35T found.".to_owned(),
            detail: None,
        }))
        .unwrap();
    fail_tx
        .send_blocking(JobEvent::Failed("No Alchitry Au V2 35T found.".to_owned()))
        .unwrap();
    cx.run_until_parked();

    // Without a matching board connected, Retry is disabled.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let retry = window.find("load-popover-retry");
        assert_eq!(retry.disabled(), Some(true));
    })
    .unwrap();

    // Once a matching Au V2 35T connects via the central manager, Retry enables automatically.
    cx.update(|cx| {
        BoardConnections::set_boards_for_test(&[Board::AuV2T35], cx);
    });
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_ne!(window.find("load-popover-retry").disabled(), Some(true));
    })
    .unwrap();

    // UnsupportedRam shows Load to Flash, disabled until a matching board is connected.
    cx.update(|cx| {
        BoardConnections::set_boards_for_test(&[], cx);
    });
    let (_dir2, window_handle2, _shell2, fail_tx2) = launch_flash_load_with_build_log(cx);
    fail_tx2
        .send_blocking(JobEvent::Load(LoadEvent::Failed {
            kind: LoadFailureKind::UnsupportedRam,
            title: "RAM load unsupported".to_owned(),
            summary: "Use flash instead.".to_owned(),
            detail: None,
        }))
        .unwrap();
    fail_tx2
        .send_blocking(JobEvent::Failed("Use flash instead.".to_owned()))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle2.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("load-popover-load-flash").disabled(),
            Some(true)
        );
    })
    .unwrap();

    cx.update(|cx| {
        BoardConnections::set_boards_for_test(&[Board::AuV2T35], cx);
    });
    cx.run_until_parked();

    cx.update_window(window_handle2.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_ne!(
            window.find("load-popover-load-flash").disabled(),
            Some(true)
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn board_pill_explains_and_ignores_incompatible_boards_with_ip_cores(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();

    // Register a Vivado IP core so iCE40 boards become incompatible with a clear reason.
    let project_dir = project_path.parent().unwrap();
    fs::create_dir_all(project_dir.join("ip")).unwrap();
    fs::write(
        project_dir.join("ip/clk_wiz_0.luc"),
        "module clk_wiz_0 (input clk_in1, output clk_out1) {\n    always {\n        clk_out1 = clk_in1\n    }\n}\n",
    )
    .unwrap();
    fs::write(project_dir.join("ip/clk_wiz_0.xci"), "<ipxact:component/>").unwrap();
    let mut alp: serde_json::Value =
        serde_json::from_slice(&fs::read(&project_path).unwrap()).unwrap();
    alp["project"]["ipCores"] = serde_json::json!([
        {
            "name": "clk_wiz_0",
            "stub": { "type": "DiskFile", "path": "ip/clk_wiz_0.luc" },
            "files": [ { "path": "ip/clk_wiz_0.xci" } ]
        }
    ]);
    fs::write(&project_path, serde_json::to_vec_pretty(&alp).unwrap()).unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);

        let status_bar = window.find("workspace-status-bar").bounds();
        let pill = window.find("status-bar-board-pill");
        assert!(pill.visible());
        assert_eq!(pill.label(), Some("Target board: Alchitry Au"));
        assert!(pill.bounds().top() >= status_bar.top());
        assert!(pill.bounds().bottom() <= status_bar.bottom());

        // Clicking opens the target board picker popup.
        window.click("status-bar-board-pill", cx);
        window.render_frame(cx);
        assert!(window.find("board-picker-popover").visible());

        // Disabled iCE40 board explains why it is incompatible and ignores clicks.
        let cu_v2 = window.find("board-picker-option-cu-v2");
        let cu_label = cu_v2.label().unwrap();
        assert!(
            cu_label.contains("clk_wiz_0") && cu_label.contains("iCE40"),
            "unexpected disabled board label: {cu_label}"
        );
        window.click("board-picker-option-cu-v2", cx);
        window.render_frame(cx);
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
    })
    .unwrap();
}

#[gpui_kit::test]
fn board_pill_switches_compatible_board_immediately(cx: &mut TestAppContext) {
    let (_plain_dir, plain_project) = project();
    set_project_board(&plain_project, Board::Au).unwrap();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, plain_project, window, cx);
        });
        window.render_frame(cx);
        window.click("status-bar-board-pill", cx);
        window.render_frame(cx);
        window.click("board-picker-option-au-v2-35t", cx);
        window.render_frame(cx);
        assert!(window.try_find("board-picker-popover").is_none());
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
        assert_eq!(
            window.find("status-bar-board-pill").label(),
            Some("Target board: Alchitry Au V2 35T")
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn board_pill_position_stays_stable_across_fps_digit_widths(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    set_project_board(&project_path, Board::AuV2T35).unwrap();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            let mut settings = shell.settings_store.settings().clone();
            settings.show_fps = true;
            shell.settings_store.update(settings).unwrap();
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);

        let initial_pill_bounds = window.find("status-bar-board-pill").bounds();
        for fps in [9, 60, 144, 240] {
            shell.update(cx, |shell, _| {
                shell.displayed_fps.fps = fps;
            });
            window.render_frame(cx);
            assert_eq!(
                window.find("status-bar-board-pill").bounds(),
                initial_pill_bounds,
                "board pill shifted when FPS changed to {fps}"
            );
        }
    })
    .unwrap();
}

fn empty_stores_at(dir: &TestDirectory, prefix: &str) -> Stores {
    Stores {
        oss_cad_user: Store::at(dir.0.join(format!("{prefix}-oss")), InstallKind::User),
        oss_cad_dev: Store::at(dir.0.join(format!("{prefix}-oss-dev")), InstallKind::Dev),
        openxc7_user: OpenXc7Store::at(dir.0.join(format!("{prefix}-xc7")), InstallKind::User),
        openxc7_dev: OpenXc7Store::at(dir.0.join(format!("{prefix}-xc7-dev")), InstallKind::Dev),
        ty_user: TyStore::at(dir.0.join(format!("{prefix}-ty"))),
        git_user: GitStore::at(dir.0.join(format!("{prefix}-git"))),
        use_host_env: false,
    }
}

#[gpui_kit::test]
fn backend_pill_disables_open_source_when_tools_missing(cx: &mut TestAppContext) {
    let (_project_dir, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();

    let dir = TestDirectory::new();
    let settings_file = dir.0.join("gui_settings.json");
    let empty_stores = empty_stores_at(&dir, "empty");

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file);
            shell.toolchain_stores_override = Some(empty_stores);
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);

        let status_bar = window.find("workspace-status-bar").bounds();
        let pill = window.find("status-bar-backend-pill");
        assert!(pill.visible());
        assert_eq!(pill.label(), Some("Build backend: Vivado"));
        assert!(pill.bounds().top() >= status_bar.top());
        assert!(pill.bounds().bottom() <= status_bar.bottom());

        // Without open source tools installed, Open Source is disabled with a clear reason.
        window.click("status-bar-backend-pill", cx);
        window.render_frame(cx);
        assert!(window.find("backend-picker-popover").visible());
        let oss_option = window.find("backend-picker-option-open-source");
        assert!(oss_option.label().unwrap().contains("unavailable"));
        window.click("backend-picker-option-open-source", cx);
        window.render_frame(cx);
        assert!(
            !shell
                .read(cx)
                .settings_store
                .settings()
                .au_pt_open_source_build
        );
        assert_eq!(
            window.find("status-bar-backend-pill").label(),
            Some("Build backend: Vivado")
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn backend_pill_switches_artix7_and_ice40_backends_independently_and_persists(
    cx: &mut TestAppContext,
) {
    let host = Platform::host().unwrap();
    let artix7_supported = supported_profiles(host).unwrap().contains(&Profile::Artix7);
    let (_project_dir, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();

    let dir = TestDirectory::new();
    let settings_file = dir.0.join("gui_settings.json");
    let seeded_stores = empty_stores_at(&dir, "seeded");

    let oss_root = seeded_stores.oss_cad_user.root().join("oss-test");
    fs::create_dir_all(&oss_root).unwrap();
    let oss_installed = Installed {
        id: "oss-test".to_owned(),
        root: oss_root.clone(),
        kind: InstallKind::User,
        release: Release {
            id: "oss-test".to_owned(),
            date: "2026-12-08".to_owned(),
            platform: host.key().to_owned(),
            url: String::new(),
            sha256: String::new(),
            size: 0,
        },
        profiles: vec![Profile::Sim, Profile::Ice40, Profile::Artix7],
        size_bytes: 0,
        smoke: SmokeReport::default(),
        installed_at: "0".to_owned(),
    };
    fs::write(
        oss_root.join("toolchain.json"),
        serde_json::to_vec(&oss_installed).unwrap(),
    )
    .unwrap();
    seeded_stores.oss_cad_user.set_active("oss-test").unwrap();

    if artix7_supported {
        let xc7_root = seeded_stores.openxc7_user.root().join("2026-12-15");
        fs::create_dir_all(&xc7_root).unwrap();
        seeded_stores
            .openxc7_user
            .write_install(&InstalledOpenXc7 {
                version: "2026-12-15".to_owned(),
                root: xc7_root,
                kind: InstallKind::User,
                platform: host.key().to_owned(),
                size_bytes: 0,
                installed_at: "0".to_owned(),
            })
            .unwrap();
        seeded_stores.openxc7_user.set_active("2026-12-15").unwrap();
    }

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            shell.toolchain_stores_override = Some(seeded_stores);
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);

        if artix7_supported {
            window.click("status-bar-backend-pill", cx);
            window.render_frame(cx);
            window.click("backend-picker-option-open-source", cx);
            window.render_frame(cx);

            assert!(window.try_find("backend-picker-popover").is_none());
            assert_eq!(
                window.find("status-bar-backend-pill").label(),
                Some("Build backend: Open Source")
            );
            assert!(
                SettingsStore::load_from(settings_file.clone())
                    .settings()
                    .au_pt_open_source_build
            );
        }

        // Switching to a Cu (iCE40) board updates the pill to iCEcube2 and lets the user toggle it independently.
        window.click("status-bar-board-pill", cx);
        window.render_frame(cx);
        window.click("board-picker-option-cu", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("status-bar-backend-pill").label(),
            Some("Build backend: iCEcube2")
        );

        window.click("status-bar-backend-pill", cx);
        window.render_frame(cx);
        window.click("backend-picker-option-open-source", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("status-bar-backend-pill").label(),
            Some("Build backend: Open Source")
        );
        assert!(
            SettingsStore::load_from(settings_file.clone())
                .settings()
                .cu_open_source_build
        );

        // Switching back to the vendor tool persists and updates the pill.
        window.click("status-bar-backend-pill", cx);
        window.render_frame(cx);
        window.click("backend-picker-option-vendor", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("status-bar-backend-pill").label(),
            Some("Build backend: iCEcube2")
        );
        assert!(
            !SettingsStore::load_from(settings_file)
                .settings()
                .cu_open_source_build
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn status_bar_shows_live_cursor_position_without_language_pill(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("status-bar-cursor-position").is_none());
        assert!(window.try_find("status-bar-language-pill").is_none());

        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);

        assert_eq!(
            window.find("status-bar-cursor-position").label(),
            Some("Cursor position: Ln 1, Col 1")
        );
        assert!(
            window.try_find("status-bar-language-pill").is_none(),
            "active file language pill should not be shown in status bar"
        );

        // Moving the cursor in the active editor updates Ln/Col cleanly.
        let editor = shell.read(cx).editor_panels[0]
            .panel
            .read(cx)
            .editor
            .clone();
        let text = editor.read(cx).value().to_string();
        let line2_start = text.find('\n').expect("multiline top file") + 1;
        let target_offset = (line2_start + 4).min(text.len());
        editor.update(cx, |state, cx| {
            state.set_selected_range(target_offset..target_offset, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("status-bar-cursor-position").label(),
            Some("Cursor position: Ln 2, Col 5")
        );
        assert!(window.try_find("status-bar-language-pill").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn status_bar_diagnostics_pill_displays_counts_and_focuses_project_summary(
    cx: &mut TestAppContext,
) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(
        &top_path,
        "module alchitry_top (input clk, output led[8]) {\n    sig err_sig[4]\n    sig warn_sig[4]\n    always {\n        led = 8b0\n        err_sig = 4b0\n        warn_sig = 4b0\n    }\n    always {\n        err_sig = 4b1\n    }\n}\n",
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        // Switch bottom dock to Build Log so clicking diagnostics pill must focus Project Summary.
        let output_id =
            gpui_kit::component::dock::PanelId::from(shell.read(cx).output_panel.entity_id());
        let output_dock = shell.read(cx).output_dock_area.clone();
        output_dock.update(cx, |area, cx| {
            area.select_panel(output_id, window, cx);
        });
        window.render_frame(cx);

        assert!(window.try_find("project-summary").is_none());
        let pill = window.find("status-bar-diagnostics-pill");
        assert!(pill.visible());
        let label = pill.label().unwrap();
        assert!(
            label.contains("error") && label.contains("warning") && !label.contains("0 errors"),
            "unexpected diagnostics pill label: {label}"
        );

        window.click("status-bar-diagnostics-pill", cx);
        window.render_frame(cx);
        assert!(window.find("project-summary").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn status_bar_fps_indicator_is_opt_in_via_appearance_ui_options(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt;

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("frame-rate-indicator").is_none(),
            "FPS indicator must be hidden by default"
        );
        window.click("application-menu", cx);
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    let settings_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    cx.update_window(settings_window, |_, window, cx| {
        window.render_frame(cx);

        // Theme page should no longer host the FPS toggle.
        window.click("settings-section-theme", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-show-fps").is_none());

        // Both Scroll Bars and UI Options live under Appearance, not Editor.
        let appearance_bounds = window
            .find("tree-content-settings-group-appearance")
            .bounds();
        let editor_bounds = window.find("tree-content-settings-group-editor").bounds();
        let scrollbars_bounds = window.find("settings-section-scrollbars").bounds();
        let ui_options_bounds = window.find("settings-section-ui-options").bounds();
        assert!(
            scrollbars_bounds.top() >= appearance_bounds.top()
                && scrollbars_bounds.bottom() <= appearance_bounds.bottom(),
            "Scroll Bars should be inside Appearance group"
        );
        assert!(
            ui_options_bounds.top() >= appearance_bounds.top()
                && ui_options_bounds.bottom() <= appearance_bounds.bottom(),
            "UI Options should be inside Appearance group"
        );
        assert!(
            scrollbars_bounds.bottom() <= editor_bounds.top(),
            "Scroll Bars should appear above Editor group"
        );

        window.click("settings-section-ui-options", cx);
        window.render_frame(cx);
        window.click("settings-show-fps", cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(shell.read(cx).settings_store.settings().show_fps);
        let fps = window.find("frame-rate-indicator");
        assert!(fps.visible());
        assert!(fps.label().unwrap().ends_with(" fps"));
    })
    .unwrap();
}
