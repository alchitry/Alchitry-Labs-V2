use std::fs;

use alchitry_diagnostics::FileId;
use gpui_kit::{
    App, AppContext, Entity, EntityInputHandler, Focusable, MouseButton, MouseDownEvent,
    MouseUpEvent, NavigationDirection, Pixels, Point, TestAppContext, Window, WindowHandle,
    base::Root, component::input::EditorState, point, px, test::TestWindowExt,
};

use crate::workspace::{SplitEditorRight, WorkspaceShell};

use super::support::{
    TestDirectory, fast_click, fast_press, open_project_for_ui_test, project, workspace,
};

fn numbered_lucid_source(module_name: &str, body_lines: usize) -> String {
    let mut source = format!("module {module_name} (\n    input clk,\n    output led[8]\n) {{\n");
    source.push_str("    always {\n");
    for i in 0..body_lines {
        source.push_str(&format!("        // marker_line_{i:02}\n"));
    }
    source.push_str("        led = 8b0\n    }\n}\n");
    source
}

fn click_editor_offset(
    window: &mut Window,
    editor: &Entity<EditorState>,
    offset: usize,
    cx: &mut App,
) -> usize {
    window.render_frame(cx);
    let bounds = editor
        .read(cx)
        .range_to_bounds(&(offset..offset + 1))
        .expect("target offset should be visible in editor");
    let pos = bounds.center();
    window.dispatch_event(
        gpui_kit::InputEvent::to_platform_input(MouseDownEvent {
            button: MouseButton::Left,
            position: pos,
            modifiers: Default::default(),
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        gpui_kit::InputEvent::to_platform_input(MouseUpEvent {
            button: MouseButton::Left,
            position: pos,
            modifiers: Default::default(),
            click_count: 1,
        }),
        cx,
    );
    window.render_frame(cx);
    editor.read(cx).cursor()
}

fn press_mouse_navigate(
    window: &mut Window,
    direction: NavigationDirection,
    position: Point<Pixels>,
    cx: &mut App,
) {
    let button = MouseButton::Navigate(direction);
    window.dispatch_event(
        gpui_kit::InputEvent::to_platform_input(MouseDownEvent {
            button,
            position,
            modifiers: Default::default(),
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        gpui_kit::InputEvent::to_platform_input(MouseUpEvent {
            button,
            position,
            modifiers: Default::default(),
            click_count: 1,
        }),
        cx,
    );
    window.render_frame(cx);
}

fn editor_for_file(shell: &Entity<WorkspaceShell>, file: FileId, cx: &App) -> Entity<EditorState> {
    shell
        .read(cx)
        .editor_panels
        .iter()
        .find(|entry| entry.panel.read(cx).file == file)
        .expect("editor panel for file should be open")
        .panel
        .read(cx)
        .editor
        .clone()
}

fn setup_multi_file_project(
    cx: &mut TestAppContext,
) -> (
    TestDirectory,
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
    FileId,
    FileId,
    FileId,
) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(&top_path, numbered_lucid_source("alchitry_top", 30)).unwrap();

    let (window_handle, shell) = workspace(cx);
    let (file_a, file_b, file_c) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let files: Vec<FileId> = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .map(|doc| doc.id)
                    .collect();
                assert!(
                    files.len() >= 3,
                    "base project should have at least 3 files"
                );
                (files[0], files[1], files[2])
            })
        })
        .unwrap();

    (directory, window_handle, shell, file_a, file_b, file_c)
}

#[gpui_kit::test]
fn mouse_back_and_forward_jump_between_clicked_locations_in_same_editor(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, file_a, _, _) = setup_multi_file_project(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let editor = editor_for_file(&shell, file_a, cx);
        let text = editor.read(cx).value().to_string();

        let off_1 = text.find("marker_line_02").unwrap();
        let off_2 = text.find("marker_line_06").unwrap();
        let off_3 = text.find("marker_line_11").unwrap();
        let off_branch = text.find("marker_line_08").unwrap();

        let clicked_1 = click_editor_offset(window, &editor, off_1, cx);
        let clicked_2 = click_editor_offset(window, &editor, off_2, cx);
        let clicked_3 = click_editor_offset(window, &editor, off_3, cx);

        assert_eq!(editor.read(cx).cursor(), clicked_3);
        let center = editor.read(cx).input_bounds().center();

        press_mouse_navigate(window, NavigationDirection::Back, center, cx);
        assert_eq!(editor.read(cx).cursor(), clicked_2);

        press_mouse_navigate(window, NavigationDirection::Back, center, cx);
        assert_eq!(editor.read(cx).cursor(), clicked_1);

        press_mouse_navigate(window, NavigationDirection::Forward, center, cx);
        assert_eq!(editor.read(cx).cursor(), clicked_2);

        press_mouse_navigate(window, NavigationDirection::Forward, center, cx);
        assert_eq!(editor.read(cx).cursor(), clicked_3);

        // Step back once, then click a new line to branch history.
        press_mouse_navigate(window, NavigationDirection::Back, center, cx);
        assert_eq!(editor.read(cx).cursor(), clicked_2);

        let clicked_branch = click_editor_offset(window, &editor, off_branch, cx);
        assert_eq!(editor.read(cx).cursor(), clicked_branch);

        // Forward entry (clicked_3) was truncated by the new click.
        press_mouse_navigate(window, NavigationDirection::Forward, center, cx);
        assert_eq!(editor.read(cx).cursor(), clicked_branch);

        // Back returns to clicked_2.
        press_mouse_navigate(window, NavigationDirection::Back, center, cx);
        assert_eq!(editor.read(cx).cursor(), clicked_2);
    })
    .unwrap();
}

#[gpui_kit::test]
fn mouse_back_and_forward_switch_tabs_and_restore_cursor_locations(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, file_a, file_b, file_c) = setup_multi_file_project(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        // Open all three tabs so we can switch between them via tab clicks.
        shell.update(cx, |shell, cx| {
            shell.open_file(file_a, window, cx).unwrap();
            shell.open_file(file_b, window, cx).unwrap();
            shell.open_file(file_c, window, cx).unwrap();
        });
        window.render_frame(cx);
        fast_click(window, format!("editor-tab-{}", file_a.0), cx);
    })
    .unwrap();
    cx.run_until_parked();

    let (editor_a, clicked_a) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));
            let editor_a = editor_for_file(&shell, file_a, cx);
            let text_a = editor_a.read(cx).value().to_string();
            let clicked_a = click_editor_offset(
                window,
                &editor_a,
                text_a.find("marker_line_09").unwrap(),
                cx,
            );

            // Click tab B.
            fast_click(window, format!("editor-tab-{}", file_b.0), cx);
            (editor_a, clicked_a)
        })
        .unwrap();
    cx.run_until_parked();

    let (editor_b, clicked_b) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));
            let editor_b = editor_for_file(&shell, file_b, cx);
            let text_b = editor_b.read(cx).value().to_string();
            let target_b = text_b
                .match_indices('\n')
                .nth(2)
                .map_or(0, |(idx, _)| (idx + 1).min(text_b.len().saturating_sub(1)));
            let clicked_b = click_editor_offset(window, &editor_b, target_b, cx);

            // Click tab C.
            fast_click(window, format!("editor-tab-{}", file_c.0), cx);
            (editor_b, clicked_b)
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_c));

        // Navigate back from anywhere in the window (e.g. over the project panel).
        let pointer = point(px(100.), px(200.));
        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));
        assert_eq!(editor_b.read(cx).cursor(), clicked_b);
        assert!(editor_b.focus_handle(cx).contains_focused(window, cx));

        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));
        assert_eq!(editor_a.read(cx).cursor(), clicked_a);
        assert!(editor_a.focus_handle(cx).contains_focused(window, cx));

        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));
        assert_eq!(editor_b.read(cx).cursor(), clicked_b);

        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_c));
    })
    .unwrap();
}

#[gpui_kit::test]
fn mouse_back_purges_closed_tab_from_navigation_history(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, file_a, file_b, _) = setup_multi_file_project(cx);

    let (editor_a, clicked_a1, panel_b) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let editor_a = editor_for_file(&shell, file_a, cx);
            let text_a = editor_a.read(cx).value().to_string();
            let clicked_a1 = click_editor_offset(
                window,
                &editor_a,
                text_a.find("marker_line_04").unwrap(),
                cx,
            );

            let panel_b =
                shell.update(cx, |shell, cx| shell.open_file(file_b, window, cx).unwrap());
            window.render_frame(cx);
            let editor_b = panel_b.read(cx).editor.clone();
            let text_b = editor_b.read(cx).value().to_string();
            let target_b = text_b
                .match_indices('\n')
                .nth(2)
                .map_or(0, |(idx, _)| (idx + 1).min(text_b.len().saturating_sub(1)));
            let _clicked_b = click_editor_offset(window, &editor_b, target_b, cx);

            // Switch back to file_a via tab click.
            fast_click(window, format!("editor-tab-{}", file_a.0), cx);
            (editor_a, clicked_a1, panel_b)
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let text_a = editor_a.read(cx).value().to_string();
        let clicked_a2 = click_editor_offset(
            window,
            &editor_a,
            text_a.find("marker_line_11").unwrap(),
            cx,
        );

        assert!(
            shell.read(cx).navigation_history.has_file(file_b),
            "file_b should be recorded in navigation history before closing"
        );
        shell.update(cx, |shell, cx| {
            shell.close_editor_panel(panel_b.entity_id(), window, cx);
        });
        window.render_frame(cx);
        assert!(
            shell
                .read(cx)
                .editor_panels
                .iter()
                .all(|entry| entry.panel.read(cx).file != file_b),
            "file_b should be closed before pressing Back"
        );
        assert!(
            !shell.read(cx).navigation_history.has_file(file_b),
            "closing file_b must purge it from the navigation history stack"
        );

        let pointer = point(px(500.), px(300.));
        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));
        assert_eq!(editor_a.read(cx).cursor(), clicked_a1);
        assert!(
            shell
                .read(cx)
                .editor_panels
                .iter()
                .all(|entry| entry.panel.read(cx).file != file_b),
            "Back must not reopen closed file_b"
        );

        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));
        assert_eq!(editor_a.read(cx).cursor(), clicked_a2);
    })
    .unwrap();
}

#[gpui_kit::test]
fn mouse_back_and_forward_switch_between_split_panes_of_same_file(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, _file_a, _, _) = setup_multi_file_project(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let left_panel = shell.read(cx).editor_panels[0].panel.clone();
        let left_editor = left_panel.read(cx).editor.clone();
        let text = left_editor.read(cx).value().to_string();

        let clicked_left = click_editor_offset(
            window,
            &left_editor,
            text.find("marker_line_03").unwrap(),
            cx,
        );

        shell.update(cx, |shell, cx| {
            shell.on_split_editor_right(&SplitEditorRight, window, cx);
        });
        window.render_frame(cx);
        assert_eq!(shell.read(cx).editor_panels.len(), 2);
        let right_panel = shell.read(cx).editor_panels[1].panel.clone();
        let right_editor = right_panel.read(cx).editor.clone();

        let clicked_right = click_editor_offset(
            window,
            &right_editor,
            text.find("marker_line_11").unwrap(),
            cx,
        );
        assert!(right_editor.focus_handle(cx).contains_focused(window, cx));

        let pointer = point(px(500.), px(300.));
        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert!(
            left_editor.focus_handle(cx).contains_focused(window, cx),
            "Back should focus the left split pane"
        );
        assert_eq!(left_editor.read(cx).cursor(), clicked_left);

        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert!(
            right_editor.focus_handle(cx).contains_focused(window, cx),
            "Forward should focus the right split pane"
        );
        assert_eq!(right_editor.read(cx).cursor(), clicked_right);
    })
    .unwrap();
}

#[gpui_kit::test]
fn mouse_back_and_forward_include_non_editor_tabs_and_respect_command_palette(
    cx: &mut TestAppContext,
) {
    let (_directory, window_handle, shell, file_a, file_b, _) = setup_multi_file_project(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let editor_a = editor_for_file(&shell, file_a, cx);
        let text_a = editor_a.read(cx).value().to_string();
        let clicked_a = click_editor_offset(
            window,
            &editor_a,
            text_a.find("marker_line_06").unwrap(),
            cx,
        );

        let panel_b = shell.update(cx, |shell, cx| shell.open_file(file_b, window, cx).unwrap());
        window.render_frame(cx);
        let editor_b = panel_b.read(cx).editor.clone();

        // Open Register Interface, then Serial Terminal.
        shell.update(cx, |shell, cx| shell.open_register_interface(window, cx));
        window.render_frame(cx);
        let reg_panel = shell.read(cx).register_interfaces[0].clone();
        assert!(
            reg_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        );

        shell.update(cx, |shell, cx| shell.open_serial_terminal(window, cx));
        window.render_frame(cx);
        let serial_panel = shell.read(cx).serial_terminals[0].clone();
        assert!(
            serial_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        );

        let pointer = point(px(500.), px(300.));
        // Back walks Serial Terminal -> Register Interface -> file_b -> file_a.
        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert!(
            reg_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        );

        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert!(editor_b.focus_handle(cx).contains_focused(window, cx));
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));

        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));
        assert_eq!(editor_a.read(cx).cursor(), clicked_a);

        // Mouse navigation is ignored while the command palette overlay is open.
        shell.update(cx, |shell, cx| shell.open_command_palette(window, cx));
        window.render_frame(cx);
        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));

        // Closing the command palette re-enables mouse navigation, walking Forward
        // through file_b -> Register Interface -> Serial Terminal.
        fast_press(window, "escape", cx);
        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert!(editor_b.focus_handle(cx).contains_focused(window, cx));

        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert!(
            reg_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        );

        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert!(
            serial_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn clicking_non_editor_tab_adds_to_backstack_and_closing_it_skips_cleanly(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, file_a, file_b, _) = setup_multi_file_project(cx);

    let (editor_a, reg_panel) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let editor_a = editor_for_file(&shell, file_a, cx);
            shell.update(cx, |shell, cx| {
                shell.open_register_interface(window, cx);
                shell.open_file(file_b, window, cx).unwrap();
            });
            window.render_frame(cx);
            let reg_panel = shell.read(cx).register_interfaces[0].clone();
            // Tab order is [file_a (0), Register Interface (1), file_b (2)].
            // Click file_a tab first.
            fast_click(window, format!("editor-tab-{}", file_a.0), cx);
            (editor_a, reg_panel)
        })
        .unwrap();
    cx.run_until_parked();

    let clicked_a = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let text_a = editor_a.read(cx).value().to_string();
            let clicked_a = click_editor_offset(
                window,
                &editor_a,
                text_a.find("marker_line_10").unwrap(),
                cx,
            );
            // Click Register Interface tab (index 1) directly in the tab bar.
            window
                .within("workspace-horizontal")
                .click(("dock-tab", 1usize), cx);
            clicked_a
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            reg_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        );
        // Switch to file_b tab (index 2).
        fast_click(window, format!("editor-tab-{}", file_b.0), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));

        let pointer = point(px(500.), px(300.));
        // Back from file_b -> Register Interface -> file_a (at clicked_a).
        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert!(
            reg_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        );

        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));
        assert_eq!(editor_a.read(cx).cursor(), clicked_a);

        // Forward back through Register Interface -> file_b.
        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert!(
            reg_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        );

        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));

        // Close Register Interface; Back from file_b skips it cleanly to file_a.
        shell.update(cx, |shell, cx| {
            shell.close_register_interface(reg_panel.entity_id(), window, cx);
        });
        window.render_frame(cx);

        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));
        assert_eq!(editor_a.read(cx).cursor(), clicked_a);
    })
    .unwrap();
}

#[gpui_kit::test]
fn split_pane_sv_preview_and_serial_terminal_child_controls_add_to_backstack(
    cx: &mut TestAppContext,
) {
    let (_directory, window_handle, shell, file_a, _, _) = setup_multi_file_project(cx);

    let (editor_a, sv_panel, clicked_1) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.activate_window();
            window.render_frame(cx);
            let editor_a = editor_for_file(&shell, file_a, cx);
            // Open SV Preview in a right split pane alongside file_a.
            let sv_panel = shell
                .update(cx, |shell, cx| shell.open_sv_preview(window, cx))
                .expect("open_sv_preview should open for active Lucid file");
            window.render_frame(cx);

            // Click back into file_a on the left split pane.
            let text_a = editor_a.read(cx).value().to_string();
            let clicked_1 = click_editor_offset(
                window,
                &editor_a,
                text_a.find("marker_line_06").unwrap(),
                cx,
            );
            window.render_frame(cx);

            // Focus SV Preview's root focus handle (covers empty/error/translating
            // states and controls outside its inner editor).
            sv_panel.read(cx).panel_focus_handle().focus(window, cx);
            window.render_frame(cx);
            (editor_a, sv_panel, clicked_1)
        })
        .unwrap();
    cx.run_until_parked();

    let (serial_panel, clicked_2) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let pointer = point(px(500.), px(300.));
            // Back from SV Preview -> file_a at clicked_1, then Forward -> SV Preview.
            press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
            assert!(editor_a.focus_handle(cx).contains_focused(window, cx));
            assert_eq!(editor_a.read(cx).cursor(), clicked_1);

            press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
            assert!(
                sv_panel
                    .read(cx)
                    .panel_focus_handle()
                    .contains_focused(window, cx)
            );

            // Open Serial Terminal and place it in the right split pane alongside
            // file_a, then click a new line in file_a (left split), then focus
            // Serial Terminal's baud_input (a sibling control outside its editor).
            shell.update(cx, |shell, cx| shell.open_serial_terminal(window, cx));
            let serial_panel = shell.read(cx).serial_terminals[0].clone();
            let right_node = shell
                .read(cx)
                .dock_area
                .read(cx)
                .layout(gpui_kit::component::dock::DockPlacement::Center)
                .unwrap()
                .find_panel_node(gpui_kit::component::dock::PanelId::from(
                    sv_panel.entity_id(),
                ))
                .unwrap();
            shell.update(cx, |shell, cx| {
                shell.dock_area.update(cx, |area, cx| {
                    area.move_panel(
                        gpui_kit::component::dock::PanelId::from(serial_panel.entity_id()),
                        gpui_kit::component::dock::InsertTarget::Tabs {
                            node: right_node,
                            ix: None,
                            activate: true,
                        },
                        window,
                        cx,
                    );
                });
            });
            window.render_frame(cx);

            let text_a = editor_a.read(cx).value().to_string();
            let clicked_2 = click_editor_offset(
                window,
                &editor_a,
                text_a.find("marker_line_12").unwrap(),
                cx,
            );
            window.render_frame(cx);
            assert!(editor_a.focus_handle(cx).contains_focused(window, cx));

            serial_panel
                .read(cx)
                .baud_input
                .focus_handle(cx)
                .focus(window, cx);
            window.render_frame(cx);
            (serial_panel, clicked_2)
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            serial_panel
                .read(cx)
                .panel_focus_handle()
                .contains_focused(window, cx)
        );
        let pointer = point(px(500.), px(300.));
        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert!(editor_a.focus_handle(cx).contains_focused(window, cx));
        assert_eq!(editor_a.read(cx).cursor(), clicked_2);

        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert!(
            serial_panel
                .read(cx)
                .panel_focus_handle()
                .contains_focused(window, cx)
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn ctrl_tab_switching_to_non_editor_tab_adds_to_backstack(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, file_a, file_b, _) = setup_multi_file_project(cx);

    let (editor_a, reg_panel) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let editor_a = editor_for_file(&shell, file_a, cx);
            shell.update(cx, |shell, cx| {
                shell.open_register_interface(window, cx);
                shell.open_file(file_b, window, cx).unwrap();
            });
            window.render_frame(cx);
            let reg_panel = shell.read(cx).register_interfaces[0].clone();
            // Tab order is [file_a (0), Register Interface (1), file_b (2)].
            fast_click(window, format!("editor-tab-{}", file_a.0), cx);
            (editor_a, reg_panel)
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let text_a = editor_a.read(cx).value().to_string();
        let clicked_a = click_editor_offset(
            window,
            &editor_a,
            text_a.find("marker_line_08").unwrap(),
            cx,
        );

        // Ctrl+Tab from file_a -> Register Interface -> file_b.
        shell.update(cx, |shell, cx| shell.switch_tab(1, window, cx));
        window.render_frame(cx);
        assert!(
            reg_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        );

        shell.update(cx, |shell, cx| shell.switch_tab(1, window, cx));
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));

        let pointer = point(px(500.), px(300.));
        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert!(
            reg_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        );

        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));
        assert_eq!(editor_a.read(cx).cursor(), clicked_a);

        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert!(
            reg_panel
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        );

        press_mouse_navigate(window, NavigationDirection::Forward, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));
    })
    .unwrap();
}

#[gpui_kit::test]
fn mouse_back_tracks_programmatic_jumps_and_adjusts_offsets_across_edits(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, file_a, file_b, _) = setup_multi_file_project(cx);

    let (editor_a, clicked_a, inserted) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let editor_a = editor_for_file(&shell, file_a, cx);
            let text_a = editor_a.read(cx).value().to_string();
            let marker_offset = text_a.find("marker_line_10").unwrap();
            let clicked_a = click_editor_offset(window, &editor_a, marker_offset, cx);

            // Programmatic jump (same path used by Go to Definition, Search, Diagnostics).
            let target_b_offset = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .get(file_b)
                .unwrap()
                .text
                .len()
                / 2;
            shell.update(cx, |shell, cx| {
                shell.open_file_at_offset(file_b, target_b_offset, window, cx);
            });
            window.render_frame(cx);
            assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));

            // Go back to file_a, insert two lines at the top, jump back to file_b,
            // then go back to file_a and confirm the saved offset tracked the edit.
            let pointer = point(px(500.), px(300.));
            press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
            assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));
            assert_eq!(editor_a.read(cx).cursor(), clicked_a);

            // Click top of file_a and insert two comment lines above clicked_a.
            let _top = click_editor_offset(window, &editor_a, 0, cx);
            let inserted = "// added line 1\n// added line 2\n";
            editor_a.update(cx, |state, cx| {
                state.replace_text_in_range(Some(0..0), inserted, window, cx);
            });
            window.render_frame(cx);
            (editor_a, clicked_a, inserted)
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let pointer = point(px(500.), px(300.));
        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert_eq!(
            editor_a.read(cx).cursor(),
            clicked_a + inserted.len(),
            "saved navigation offset should shift forward by the inserted bytes"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn mouse_back_skips_deleted_file_and_lands_on_previous_valid_tab(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, file_a, file_b, file_c) = setup_multi_file_project(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let editor_a = editor_for_file(&shell, file_a, cx);
        let text_a = editor_a.read(cx).value().to_string();
        let clicked_a = click_editor_offset(
            window,
            &editor_a,
            text_a.find("marker_line_08").unwrap(),
            cx,
        );

        let panel_b = shell.update(cx, |shell, cx| shell.open_file(file_b, window, cx).unwrap());
        window.render_frame(cx);
        let _panel_c = shell.update(cx, |shell, cx| shell.open_file(file_c, window, cx).unwrap());
        window.render_frame(cx);

        // Remove file_b from the project as if deleted on disk and removed.
        shell.update(cx, |shell, cx| {
            shell.close_deleted_file_tab(panel_b.entity_id(), window, cx);
        });
        window.render_frame(cx);

        let pointer = point(px(500.), px(300.));
        press_mouse_navigate(window, NavigationDirection::Back, pointer, cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));
        assert_eq!(editor_a.read(cx).cursor(), clicked_a);
    })
    .unwrap();
}

#[gpui_kit::test]
fn double_and_triple_clicking_do_not_create_duplicate_history_steps(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, file_a, _, _) = setup_multi_file_project(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let editor = editor_for_file(&shell, file_a, cx);
        let text = editor.read(cx).value().to_string();

        let off_1 = text.find("marker_line_02").unwrap();
        let off_2 = text.find("marker_line_08").unwrap();
        let clicked_1 = click_editor_offset(window, &editor, off_1, cx);

        // Triple-click on line 8 (fires click_count=1, 2, 3, where triple-click
        // selects through the trailing newline onto line 9).
        let bounds = editor
            .read(cx)
            .range_to_bounds(&(off_2..off_2 + 1))
            .unwrap();
        let pos = bounds.center();
        for click_count in [1, 2, 3] {
            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(MouseDownEvent {
                    button: MouseButton::Left,
                    position: pos,
                    modifiers: Default::default(),
                    click_count,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(MouseUpEvent {
                    button: MouseButton::Left,
                    position: pos,
                    modifiers: Default::default(),
                    click_count,
                }),
                cx,
            );
        }
        window.render_frame(cx);

        // A single Back should jump straight back to line 2 without stopping
        // on the next line selected by the triple-click.
        press_mouse_navigate(window, NavigationDirection::Back, pos, cx);
        assert_eq!(editor.read(cx).cursor(), clicked_1);
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_replace_all_remaps_saved_navigation_offsets(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, file_a, _, _) = setup_multi_file_project(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let editor_a = editor_for_file(&shell, file_a, cx);
        let text_a = editor_a.read(cx).value().to_string();

        let off_early = text_a.find("marker_line_02").unwrap();
        let off_later = text_a.find("marker_line_09").unwrap();
        let clicked_later = click_editor_offset(window, &editor_a, off_later, cx);
        let _clicked_early = click_editor_offset(window, &editor_a, off_early, cx);

        // Replace `marker_line_02` with a longer string above `clicked_later`.
        let replacement = "marker_line_02_expanded_text";
        let delta = replacement.len() - "marker_line_02".len();
        shell.update(cx, |shell, cx| {
            shell
                .apply_project_replace_all(
                    "marker_line_02",
                    replacement,
                    crate::services::search::ProjectSearchOptions::default(),
                    window,
                    cx,
                )
                .unwrap();
        });
        window.render_frame(cx);

        let center = editor_a.read(cx).input_bounds().center();
        press_mouse_navigate(window, NavigationDirection::Back, center, cx);
        assert_eq!(
            editor_a.read(cx).cursor(),
            clicked_later + delta,
            "Replace All above a saved navigation offset should shift that offset"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn mouse_back_and_forward_scroll_to_reveal_offscreen_locations(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(&top_path, numbered_lucid_source("alchitry_top", 120)).unwrap();

    let (window_handle, shell) = workspace(cx);
    let file_a = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                shell.editor_panels[0].panel.read(cx).file
            })
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let editor = editor_for_file(&shell, file_a, cx);
        let text = editor.read(cx).value().to_string();
        let top_off = text.find("marker_line_01").unwrap();
        let far_off = text.find("marker_line_95").unwrap();

        let clicked_top = click_editor_offset(window, &editor, top_off, cx);

        // Jump to far_off (line 95) so the editor scrolls down, then click there.
        shell.update(cx, |shell, cx| {
            shell.open_file_at_offset(file_a, far_off, window, cx);
        });
        window.render_frame(cx);
        let clicked_far = click_editor_offset(window, &editor, far_off, cx);
        assert!(
            editor
                .read(cx)
                .range_to_bounds(&(clicked_top..clicked_top + 1))
                .is_none(),
            "top location should be scrolled out of view while at line 95"
        );

        let center = editor.read(cx).input_bounds().center();
        press_mouse_navigate(window, NavigationDirection::Back, center, cx);
        assert_eq!(editor.read(cx).cursor(), clicked_top);
        assert!(
            editor
                .read(cx)
                .range_to_bounds(&(clicked_top..clicked_top + 1))
                .is_some(),
            "Back should scroll the editor to reveal the top location"
        );

        press_mouse_navigate(window, NavigationDirection::Forward, center, cx);
        assert_eq!(editor.read(cx).cursor(), clicked_far);
        assert!(
            editor
                .read(cx)
                .range_to_bounds(&(clicked_far..clicked_far + 1))
                .is_some(),
            "Forward should scroll the editor to reveal the far location"
        );
    })
    .unwrap();
}
