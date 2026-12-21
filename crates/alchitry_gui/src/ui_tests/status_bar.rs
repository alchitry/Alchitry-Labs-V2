use std::fs;

use alchitry_boards::Board;
use alchitry_interface::LoadStage;
use alchitry_project::set_project_board;
use gpui_kit::{
    AppContext, InputEvent, MouseMoveEvent, TestAppContext, component::ActiveTheme,
    test::TestWindowExt,
};

use crate::{
    services::jobs::{JobEvent, JobHandle, LoadEvent, LoadFailureKind, LoadTarget},
    workspace::load_status::LoadUiState,
};

use super::support::{open_project_for_ui_test, project, workspace};

#[gpui_kit::test]
fn load_progress_stays_in_status_bar_pill_and_preserves_build_log(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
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

    tx.send_blocking(JobEvent::Load(LoadEvent::Started {
        board: Some(Board::AuV2T35),
        target: LoadTarget::Flash,
        file_name: Some("au_v2_35t.bin".to_owned()),
        total_bytes: Some(1024 * 1024),
    }))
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

    // Completing the load updates the pill, collapses the popover, and still preserves the build log.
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

        // Re-opening the popover shows completion without a Serial Terminal button.
        window.click("status-bar-load-pill", cx);
        window.render_frame(cx);
        assert!(window.find("load-status-popover").visible());
        assert!(window.try_find("load-popover-serial").is_none());

        let output = shell.read(cx).shared.job_output.borrow().clone();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0], "[Vivado] write_bitstream completed");
    })
    .unwrap();

    // A failure automatically opens the popover with actionable recovery and does not touch the build log.
    let (fail_tx, fail_job) = JobHandle::for_test();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.load_status = Some(LoadUiState::new_starting(
                Some(Board::AuV2T35),
                LoadTarget::Flash,
            ));
            shell.launch_load_job(fail_job, window, cx);
        });
    })
    .unwrap();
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
        assert_eq!(output.len(), 2);
    })
    .unwrap();
}

#[gpui_kit::test]
fn status_bar_board_pill_switches_boards_and_explains_disabled_boards(cx: &mut TestAppContext) {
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
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        window.render_frame(cx);

        let status_bar = window.find("workspace-status-bar").bounds();
        let pill = window.find("status-bar-board-pill");
        assert!(pill.visible());
        assert_eq!(pill.label().as_deref(), Some("Target board: Alchitry Au"));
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

    // On a project without IP cores, clicking a compatible board switches immediately.
    let (_plain_dir, plain_project) = project();
    set_project_board(&plain_project, Board::Au).unwrap();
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
            window.find("status-bar-board-pill").label().as_deref(),
            Some("Target board: Alchitry Au V2 35T")
        );

        // Changing FPS width (1 digit vs 3 digits) must not shift the board pill.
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

#[gpui_kit::test]
fn board_picker_options_have_distinct_hover_colors_in_dark_and_light_themes(
    cx: &mut TestAppContext,
) {
    use crate::workspace::board_option_hover_colors;

    let (_directory, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);
        window.click("status-bar-board-pill", cx);
        window.render_frame(cx);

        let dark_theme = cx.theme();
        let (dark_hover, dark_disabled_hover) =
            board_option_hover_colors(dark_theme.popover, dark_theme.accent);
        assert_eq!(dark_hover, dark_theme.tokens.accent.color);
        assert_eq!(dark_theme.accent_foreground, dark_theme.popover_foreground);
        assert_ne!(dark_hover, dark_theme.popover);
        assert_ne!(dark_disabled_hover, dark_theme.popover);
        assert!(dark_hover.l > dark_disabled_hover.l);
        assert!(dark_disabled_hover.l > dark_theme.popover.l);

        let option_bounds = window.find("board-picker-option-au-v2-35t").bounds();
        window.dispatch_event(
            InputEvent::to_platform_input(MouseMoveEvent {
                position: option_bounds.center(),
                pressed_button: None,
                modifiers: window.modifiers(),
            }),
            cx,
        );
        window.render_frame(cx);
        assert!(window.find("board-picker-option-au-v2-35t").visible());

        crate::theme::LabsTheme::light().apply(cx);
        window.render_frame(cx);

        let light_theme = cx.theme();
        let (light_hover, light_disabled_hover) =
            board_option_hover_colors(light_theme.popover, light_theme.accent);
        assert_eq!(light_hover, light_theme.tokens.accent.color);
        assert_eq!(
            light_theme.accent_foreground,
            light_theme.popover_foreground
        );
        assert_ne!(light_hover, light_theme.popover);
        assert_ne!(light_disabled_hover, light_theme.popover);
        assert!(light_hover.l < light_disabled_hover.l);
        assert!(light_disabled_hover.l < light_theme.popover.l);
    })
    .unwrap();
}
