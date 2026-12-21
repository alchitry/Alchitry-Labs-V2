use alchitry_boards::Board;
use alchitry_project::set_project_board;
use gpui_kit::{
    AppContext, TestAppContext,
    component::dock::PanelId,
    px,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    services::jobs::{JobEvent, JobHandle},
    workspace::BuildState,
};

use super::support::{open_project_for_ui_test, project, workspace};

#[gpui_kit::test]
fn build_toolbar_button_is_replaced_by_cancel_while_a_job_runs(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let (sender, job) = JobHandle::for_test();
    let initial_buttons = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            window.render_frame(cx);
            (
                window.try_find("build-project").is_some(),
                window.try_find("cancel-job").is_some(),
            )
        })
        .unwrap();
    assert!(initial_buttons.0);
    assert!(!initial_buttons.1);

    let running_buttons = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.launch_job(job, "Test job", window, cx);
            });
            window.render_frame(cx);
            (
                window.try_find("build-project").is_some(),
                window.try_find("cancel-job").is_some(),
            )
        })
        .unwrap();
    assert!(!running_buttons.0);
    assert!(running_buttons.1);

    sender
        .send_blocking(JobEvent::Finished {
            message: "Test job complete".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();
    let finished_buttons = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            (
                window.try_find("build-project").is_some(),
                window.try_find("cancel-job").is_some(),
            )
        })
        .unwrap();
    assert!(finished_buttons.0);
    assert!(!finished_buttons.1);
}

fn ram_button_visible_for_board(cx: &mut TestAppContext, board: Board) -> bool {
    let (_directory, path) = project();
    set_project_board(&path, board).unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path, window, cx)
        });
        window.render_frame(cx);
        window.try_find("load-ram").is_some_and(|button| {
            let size = button.bounds().size;
            size.width > px(0.) && size.height > px(0.)
        })
    })
    .unwrap()
}

#[gpui_kit::test]
fn application_menu_omits_board_selection(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);
        window.click("application-menu", cx);
        window.render_frame(cx);
        assert!(window.try_find_by_label("New Project").is_some());
        assert!(window.try_find_by_label("Settings…").is_some());
        assert!(window.try_find_by_label("Board").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn ram_toolbar_button_is_hidden_only_on_boards_without_ram_loading(cx: &mut TestAppContext) {
    assert!(ram_button_visible_for_board(cx, Board::Au));
    assert!(!ram_button_visible_for_board(cx, Board::Cu));
}

#[gpui_kit::test]
fn component_library_toolbar_shows_vivado_options_only_for_artix_boards(cx: &mut TestAppContext) {
    let (_directory, au_project) = project();
    set_project_board(&au_project, Board::Au).unwrap();
    let (au_window, au_shell) = workspace(cx);
    let vivado_options_visible = cx
        .update_window(au_window.into(), |_, window, cx| {
            au_shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, au_project, window, cx)
            });
            window.render_frame(cx);
            window.click("component-library", cx);
            window.render_frame(cx);
            window.find_all_by_label("Component Library").len() >= 2
                && window.try_find_by_label("Vivado IP Catalog").is_some()
                && window
                    .try_find_by_label("Generate MIG Core (DDR)")
                    .is_some()
        })
        .unwrap();
    assert!(vivado_options_visible);

    let (_directory, cu_project) = project();
    set_project_board(&cu_project, Board::Cu).unwrap();
    let (cu_window, cu_shell) = workspace(cx);
    let library_opened_directly = cx
        .update_window(cu_window.into(), |_, window, cx| {
            cu_shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, cu_project, window, cx)
            });
            window.render_frame(cx);
            window.click("component-library", cx);
            cu_shell.read(cx).dialog_window_pending
        })
        .unwrap();
    assert!(library_opened_directly);
}

#[gpui_kit::test]
fn external_vivado_tool_blocks_the_main_window_like_a_dialog(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    shell.update(cx, |shell, _| shell.external_tool_running = true);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_some());
    })
    .unwrap();

    shell.update(cx, |shell, _| shell.external_tool_running = false);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_none());
    })
    .unwrap();
}

fn finish_test_build(cx: &mut TestAppContext, success: bool) -> (bool, bool) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let (sender, job) = JobHandle::for_test();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Running);
            shell.launch_job(job, "Building project", window, cx);
        });
        let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
        let output_dock = shell.read(cx).output_dock_area.clone();
        output_dock.update(cx, |area, cx| {
            area.select_panel(output_id, window, cx);
        });
    })
    .unwrap();
    sender
        .send_blocking(JobEvent::BuildReport {
            timing: None,
            utilization: None,
        })
        .unwrap();
    sender
        .send_blocking(JobEvent::Finished {
            message: "Build complete".to_owned(),
            success,
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        (
            window
                .try_find("project-summary-region")
                .is_some_and(|element| element.visible()),
            window
                .try_find("output-region")
                .is_some_and(|element| element.visible()),
        )
    })
    .unwrap()
}

#[gpui_kit::test]
fn successful_build_focuses_project_summary_tab(cx: &mut TestAppContext) {
    let (summary_visible, output_visible) = finish_test_build(cx, true);

    assert!(summary_visible);
    assert!(!output_visible);
}

#[gpui_kit::test]
fn failed_build_keeps_output_tab_focused(cx: &mut TestAppContext) {
    let (summary_visible, output_visible) = finish_test_build(cx, false);

    assert!(!summary_visible);
    assert!(output_visible);
}
